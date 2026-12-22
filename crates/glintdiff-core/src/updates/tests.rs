use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::thread;
use std::time::Duration;

use crate::config::{AppConfig, UpdateChannel, UpdateCheckMode};

use super::*;

fn test_secret(byte: u8) -> [u8; 32] {
    [byte; 32]
}

fn sample_build_input(
    version: &str,
    channel: &str,
    sequence: u64,
    url_base: &str,
) -> ManifestBuildInput {
    ManifestBuildInput {
        app: APP_NAME.to_string(),
        artifact: ARTIFACT_NAME.to_string(),
        channel: channel.to_string(),
        sequence,
        version: version.to_string(),
        rollout_percent: 100,
        required: false,
        notes: Some(format!(
            "https://github.com/niklasfp/glintdiff/releases/tag/v{version}"
        )),
        targets: vec![
            TargetBuildInput {
                target_key: "darwin-aarch64".to_string(),
                url: format!("{url_base}/glintdiff-gui-v{version}-aarch64-apple-darwin.zip"),
                size: 12_345_678,
                sha256: "a".repeat(64),
            },
            TargetBuildInput {
                target_key: "linux-x86_64-zst".to_string(),
                url: format!(
                    "{url_base}/glintdiff-gui-v{version}-x86_64-unknown-linux-gnu.tar.zst"
                ),
                size: 11_111_111,
                sha256: "b".repeat(64),
            },
            TargetBuildInput {
                target_key: "cli-darwin-aarch64".to_string(),
                url: format!("{url_base}/glintdiff-v{version}-aarch64-apple-darwin.tar.gz"),
                size: 4_567_890,
                sha256: "c".repeat(64),
            },
            TargetBuildInput {
                target_key: "cli-linux-x86_64".to_string(),
                url: format!("{url_base}/glintdiff-v{version}-x86_64-unknown-linux-gnu.tar.gz"),
                size: 4_321_000,
                sha256: "d".repeat(64),
            },
        ],
    }
}

struct LoopbackServer {
    base_url: String,
    _handle: thread::JoinHandle<()>,
}

impl LoopbackServer {
    fn start(
        max_requests: usize,
        handler: impl Fn(&str) -> (u16, String, Duration) + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let handle = thread::spawn(move || {
            for _ in 0..max_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body, delay) = handler(path);
                if !delay.is_zero() {
                    thread::sleep(delay);
                }
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    500 => "Internal Server Error",
                    _ => "Response",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{}", addr.port()),
            _handle: handle,
        }
    }
}

#[test]
fn default_config_is_manual_and_suppresses_startup_network_checks() {
    let cfg = AppConfig::default();
    assert_eq!(cfg.updates.check, UpdateCheckMode::Manual);
    assert_eq!(cfg.updates.channel, UpdateChannel::Stable);

    // Default serialized config omits `[updates]`.
    let toml_text = toml::to_string(&cfg).expect("serialize default config");
    assert!(!toml_text.contains("[updates]"), "{toml_text}");

    // Manual mode never auto-checks even on an interactive release build.
    assert!(!should_auto_check(AutoCheckInputs {
        mode: UpdateCheckMode::Manual,
        headless: false,
        mcp: false,
        ci: false,
        debug_build: false,
    }));

    // Auto mode is allowed only for interactive non-CI release builds.
    assert!(should_auto_check(AutoCheckInputs {
        mode: UpdateCheckMode::Auto,
        headless: false,
        mcp: false,
        ci: false,
        debug_build: false,
    }));
    assert!(!should_auto_check(AutoCheckInputs {
        mode: UpdateCheckMode::Auto,
        headless: true,
        mcp: false,
        ci: false,
        debug_build: false,
    }));
    assert!(!should_auto_check(AutoCheckInputs {
        mode: UpdateCheckMode::Auto,
        headless: false,
        mcp: true,
        ci: false,
        debug_build: false,
    }));
    assert!(!should_auto_check(AutoCheckInputs {
        mode: UpdateCheckMode::Auto,
        headless: false,
        mcp: false,
        ci: true,
        debug_build: false,
    }));
    assert!(!should_auto_check(AutoCheckInputs {
        mode: UpdateCheckMode::Auto,
        headless: false,
        mcp: false,
        ci: false,
        debug_build: true,
    }));
}

#[test]
fn the_compile_time_key_check_agrees_with_the_parser() {
    let one = encode_base64(&public_key_from_secret(&test_secret(0x11)));
    let two = encode_base64(&public_key_from_secret(&test_secret(0x22)));
    let cases = [
        String::new(),
        one.clone(),
        format!("{one},{two}"),
        format!(" {one}\n{two}\n"),
        format!("{one}{two}"),
        format!("{one},{}", &two[1..]),
        format!("{one},{two}="),
        format!("{one},{}", two.replacen(&two[..1], "*", 1)),
        format!("{}B=", "A".repeat(42)),
        format!("{}E=", "A".repeat(42)),
        "not a key".to_string(),
    ];
    for raw in cases {
        assert_eq!(
            super::trust::public_keys_well_formed(&raw),
            parse_public_keys(&raw).is_ok(),
            "{raw:?}"
        );
    }
}

#[test]
fn valid_signature_and_rotated_public_key_verify_strictly() {
    let key1 = test_secret(0x11);
    let key2 = test_secret(0x22);
    let pub1 = public_key_from_secret(&key1);
    let pub2 = public_key_from_secret(&key2);

    let url_base = "https://github.com/niklasfp/glintdiff/releases/download/v0.2.0";
    let input = sample_build_input("0.2.0", "stable", 10, url_base);

    // Signed with key1, verified with [pub1].
    let json1 = build_and_sign_manifest(&input, &key1).expect("sign with key1");
    let manifest1 = parse_manifest(
        &json1,
        "https://github.com/niklasfp/glintdiff/releases/latest/download/latest.json",
    )
    .expect("parse manifest1");
    verify_manifest_all_targets(&manifest1, &[pub1]).expect("verify with pub1");

    // Signed with rotated key2, verified with [pub1, pub2].
    let json2 = build_and_sign_manifest(&input, &key2).expect("sign with key2");
    let manifest2 = parse_manifest(
        &json2,
        "https://github.com/niklasfp/glintdiff/releases/latest/download/latest.json",
    )
    .expect("parse manifest2");
    assert!(verify_manifest_all_targets(&manifest2, &[pub1]).is_err());
    verify_manifest_all_targets(&manifest2, &[pub1, pub2]).expect("verify with rotated pub2");
}

#[test]
fn tampered_manifest_fields_and_missing_keys_are_rejected() {
    let key = test_secret(0x33);
    let pub_key = public_key_from_secret(&key);
    let url_base = "https://github.com/niklasfp/glintdiff/releases/download/v0.2.0";
    let input = sample_build_input("0.2.0", "stable", 12, url_base);
    let json = build_and_sign_manifest(&input, &key).expect("sign");
    let manifest_url = "https://github.com/niklasfp/glintdiff/releases/latest/download/latest.json";

    // Empty trusted keys fails closed.
    let manifest = parse_manifest(&json, manifest_url).expect("parse");
    let err = verify_manifest_all_targets(&manifest, &[]).unwrap_err();
    assert_eq!(err.kind, UpdateErrorKind::Unsupported);

    // Tampered version.
    let mut bad_ver = manifest.clone();
    bad_ver.release.version = "0.2.1".to_string();
    assert_eq!(
        verify_manifest_all_targets(&bad_ver, &[pub_key])
            .unwrap_err()
            .kind,
        UpdateErrorKind::Verification
    );

    // Tampered sequence.
    let mut bad_seq = manifest.clone();
    bad_seq.sequence = 13;
    assert_eq!(
        verify_manifest_all_targets(&bad_seq, &[pub_key])
            .unwrap_err()
            .kind,
        UpdateErrorKind::Verification
    );

    // Tampered size.
    let mut bad_size = manifest.clone();
    bad_size
        .release
        .targets
        .get_mut("darwin-aarch64")
        .unwrap()
        .size += 1;
    assert_eq!(
        verify_manifest_all_targets(&bad_size, &[pub_key])
            .unwrap_err()
            .kind,
        UpdateErrorKind::Verification
    );

    // Tampered sha256.
    let mut bad_sha = manifest.clone();
    bad_sha
        .release
        .targets
        .get_mut("darwin-aarch64")
        .unwrap()
        .sha256 = "f".repeat(64);
    assert_eq!(
        verify_manifest_all_targets(&bad_sha, &[pub_key])
            .unwrap_err()
            .kind,
        UpdateErrorKind::Verification
    );

    // Missing signature.
    let mut no_sig = manifest.clone();
    no_sig
        .release
        .targets
        .get_mut("darwin-aarch64")
        .unwrap()
        .signature = None;
    assert_eq!(
        verify_manifest_all_targets(&no_sig, &[pub_key])
            .unwrap_err()
            .kind,
        UpdateErrorKind::Verification
    );

    // Corrupted signature bytes.
    let mut bad_sig = manifest;
    bad_sig
        .release
        .targets
        .get_mut("darwin-aarch64")
        .unwrap()
        .signature = Some(encode_base64(&[0u8; 64]));
    assert_eq!(
        verify_manifest_all_targets(&bad_sig, &[pub_key])
            .unwrap_err()
            .kind,
        UpdateErrorKind::Verification
    );
}

#[test]
fn monotonic_sequence_rejects_downgrade_and_equivocation_only_after_signature_passes() {
    let key = test_secret(0x44);
    let pub_key = public_key_from_secret(&key);
    let policy = UpdateTrustPolicy::with_keys(vec![pub_key]);

    let meta_seq_10 = TargetSigningMeta {
        app: APP_NAME,
        artifact: ARTIFACT_NAME,
        channel: "stable",
        sequence: 10,
        version: "0.2.0",
        target_key: "darwin-aarch64",
        size: 1024,
        sha256: &"a".repeat(64),
    };
    let sig_10 = sign_target(&key, meta_seq_10).expect("sign seq 10");
    let state_10 = policy
        .verify_target(meta_seq_10, Some(&sig_10), None)
        .expect("seq 10 ok")
        .expect("sequence state");
    assert_eq!(state_10.last_sequence, 10);

    // Same sequence + same digest is idempotent.
    let same = policy
        .verify_target(meta_seq_10, Some(&sig_10), Some(&state_10))
        .expect("idempotent");
    assert_eq!(same, Some(state_10.clone()));

    // Lower sequence is rejected as downgrade.
    let meta_seq_9 = TargetSigningMeta {
        sequence: 9,
        ..meta_seq_10
    };
    let sig_9 = sign_target(&key, meta_seq_9).expect("sign seq 9");
    let err = policy
        .verify_target(meta_seq_9, Some(&sig_9), Some(&state_10))
        .unwrap_err();
    assert_eq!(
        err.kind,
        UpdateErrorKind::DowngradeRejected {
            current: 10,
            offered: 9
        }
    );

    // Same sequence + different checksum is rejected as equivocation.
    let meta_equiv = TargetSigningMeta {
        sha256: &"b".repeat(64),
        ..meta_seq_10
    };
    let sig_equiv = sign_target(&key, meta_equiv).expect("sign equiv");
    let err = policy
        .verify_target(meta_equiv, Some(&sig_equiv), Some(&state_10))
        .unwrap_err();
    assert_eq!(
        err.kind,
        UpdateErrorKind::EquivocationRejected { sequence: 10 }
    );

    // Higher sequence advances high-water mark.
    let meta_seq_11 = TargetSigningMeta {
        sequence: 11,
        version: "0.3.0",
        sha256: &"b".repeat(64),
        ..meta_seq_10
    };
    let sig_11 = sign_target(&key, meta_seq_11).expect("sign seq 11");
    let state_11 = policy
        .verify_target(meta_seq_11, Some(&sig_11), Some(&state_10))
        .expect("seq 11 ok")
        .expect("state 11");
    assert_eq!(state_11.last_sequence, 11);
}

#[test]
fn loopback_stable_check_persists_sequence_and_rejects_rollback() {
    let key = test_secret(0x55);
    let pub_key = public_key_from_secret(&key);
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_path = tmp.path().join("updates.json");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");
    let url_base = format!("{base_url}/releases/download/v0.2.0");
    let manifest_v2 =
        build_and_sign_manifest(&sample_build_input("0.2.0", "stable", 20, &url_base), &key)
            .unwrap();
    let manifest_v1_rollback = build_and_sign_manifest(
        &sample_build_input(
            "0.1.9",
            "stable",
            19,
            &format!("{base_url}/releases/download/v0.1.9"),
        ),
        &key,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let bg = thread::spawn(move || {
        for call in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let path = req_str
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            assert_eq!(path, "/releases/latest/download/latest.json");
            hits_clone.fetch_add(1, AtomicOrdering::SeqCst);
            let body = if call == 0 {
                &manifest_v2
            } else {
                &manifest_v1_rollback
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });

    let req = UpdateCheckRequest {
        product: UpdateProduct::Cli,
        current_version: "0.1.0".to_string(),
        channel: UpdateChannel::Stable,
        os: "macos".to_string(),
        arch: "aarch64".to_string(),
        can_self_update: false,
        trust: UpdateTrustPolicy::with_keys(vec![pub_key]),
        endpoints: UpdateEndpoints {
            web_base: base_url.clone(),
            api_base: base_url.clone(),
            manifest_asset: "latest.json".to_string(),
        },
        state_file: Some(state_path.clone()),
        timeout: Duration::from_secs(5),
    };

    let outcome = check_for_updates(&req).expect("first check succeeds");
    match outcome {
        UpdateCheckOutcome::Available(up) => {
            assert_eq!(up.version, "0.2.0");
            assert_eq!(up.sequence, 20);
            assert_eq!(up.target_key, "cli-darwin-aarch64");
            // release_url is always derived from trusted web_base + signed version, never notes.
            assert_eq!(up.release_url, format!("{base_url}/releases/tag/v0.2.0"));
        }
        other => panic!("expected Available, got {other:?}"),
    }

    // Persisted sequence high-water mark is 20 for (stable, cli-darwin-aarch64).
    let saved = UpdateStateFile::load(&state_path);
    assert_eq!(
        saved
            .get_sequence("stable", "cli-darwin-aarch64")
            .map(|s| s.last_sequence),
        Some(20)
    );

    // Second check gets sequence 19 -> rejected as downgrade.
    let err = check_for_updates(&req).unwrap_err();
    assert_eq!(
        err.kind,
        UpdateErrorKind::DowngradeRejected {
            current: 20,
            offered: 19
        }
    );
    bg.join().unwrap();
    assert_eq!(hits.load(AtomicOrdering::SeqCst), 2);
}

#[test]
fn sequence_state_is_partitioned_by_channel_and_target_and_pins_download_url() {
    let key = test_secret(0x56);
    let pub_key = public_key_from_secret(&key);
    let tmp = tempfile::tempdir().expect("tempdir");
    let state_path = tmp.path().join("updates.json");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");

    // 1. Prerelease manifest at sequence 30, stable manifest at sequence 20, plus an untrusted
    //    notes URL and an untrusted off-origin download URL test manifest.
    let mut stable_input = sample_build_input(
        "0.2.0",
        "stable",
        20,
        &format!("{base}/releases/download/v0.2.0"),
    );
    stable_input.notes = Some("https://untrusted.example/fake-notes".to_string());
    let stable_manifest = build_and_sign_manifest(&stable_input, &key).unwrap();

    let pre_manifest = build_and_sign_manifest(
        &sample_build_input(
            "0.2.1-rc.1",
            "prerelease",
            30,
            &format!("{base}/releases/download/v0.2.1-rc.1"),
        ),
        &key,
    )
    .unwrap();

    let evil_download_manifest = build_and_sign_manifest(
        &sample_build_input(
            "0.3.0",
            "stable",
            40,
            "https://evil.example/releases/download/v0.3.0",
        ),
        &key,
    )
    .unwrap();

    let api_response = serde_json::json!([
        {
            "tag_name": "v0.2.1-rc.1",
            "draft": false,
            "prerelease": true,
            "assets": [{ "name": "latest.json", "browser_download_url": format!("{base}/pre/latest.json") }]
        }
    ])
    .to_string();

    let bg = thread::spawn(move || {
        // Expect 5 requests:
        // 1: prerelease API list, 2: prerelease latest.json,
        // 3: stable CLI latest.json, 4: stable GUI latest.json,
        // 5: evil download URL latest.json
        let mut stable_hits = 0usize;
        for _ in 0..5 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let path = req_str
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let body = if path.starts_with("/releases?") {
                &api_response
            } else if path == "/pre/latest.json" {
                &pre_manifest
            } else if path == "/releases/latest/download/latest.json" {
                stable_hits += 1;
                if stable_hits <= 2 {
                    &stable_manifest
                } else {
                    &evil_download_manifest
                }
            } else {
                panic!("unexpected path: {path}");
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });

    let base_req = UpdateCheckRequest {
        product: UpdateProduct::Cli,
        current_version: "0.1.0".to_string(),
        channel: UpdateChannel::Prerelease,
        os: "macos".to_string(),
        arch: "aarch64".to_string(),
        can_self_update: false,
        trust: UpdateTrustPolicy::with_keys(vec![pub_key]),
        endpoints: UpdateEndpoints {
            web_base: base.clone(),
            api_base: base.clone(),
            manifest_asset: "latest.json".to_string(),
        },
        state_file: Some(state_path.clone()),
        timeout: Duration::from_secs(5),
    };

    // Prerelease check at sequence 30 succeeds.
    let pre = check_for_updates(&base_req).expect("prerelease check ok");
    assert!(matches!(pre, UpdateCheckOutcome::Available(up) if up.version == "0.2.1-rc.1"));

    // Stable CLI check at lower sequence 20 succeeds (distinct channel partition) and ignores
    // unsigned `notes` URL.
    let stable_cli_req = UpdateCheckRequest {
        channel: UpdateChannel::Stable,
        ..base_req.clone()
    };
    let cli = check_for_updates(&stable_cli_req).expect("stable CLI check ok");
    match cli {
        UpdateCheckOutcome::Available(up) => {
            assert_eq!(up.release_url, format!("{base}/releases/tag/v0.2.0"));
            assert!(!up.release_url.contains("untrusted.example"));
        }
        other => panic!("expected Available, got {other:?}"),
    }

    // Stable GUI check at the SAME sequence 20 (different target_key & digest) succeeds (distinct
    // target partition, no false equivocation!).
    let stable_gui_req = UpdateCheckRequest {
        product: UpdateProduct::Gui,
        channel: UpdateChannel::Stable,
        ..base_req
    };
    let gui = check_for_updates(&stable_gui_req).expect("stable GUI check ok");
    assert!(matches!(gui, UpdateCheckOutcome::Available(up) if up.target_key == "darwin-aarch64"));

    // Off-origin unsigned `target.url` must be rejected even with a valid signature.
    let evil_err = check_for_updates(&stable_cli_req).unwrap_err();
    assert_eq!(evil_err.kind, UpdateErrorKind::Verification);
    assert!(
        evil_err.message.contains("outside expected release path"),
        "{}",
        evil_err.message
    );

    bg.join().unwrap();
}

#[test]
fn prerelease_channel_filtering_enforces_stable_vs_prerelease() {
    let key = test_secret(0x66);
    let pub_key = public_key_from_secret(&key);

    // 1. Stable channel rejects a prerelease manifest served on latest.json.
    let pre_json = build_and_sign_manifest(
        &sample_build_input(
            "0.2.0-rc.1",
            "prerelease",
            30,
            "https://github.com/niklasfp/glintdiff/releases/download/v0.2.0-rc.1",
        ),
        &key,
    )
    .unwrap();
    let stable_server = LoopbackServer::start(1, move |_| (200, pre_json.clone(), Duration::ZERO));
    let stable_req = UpdateCheckRequest {
        product: UpdateProduct::Gui,
        current_version: "0.1.0".to_string(),
        channel: UpdateChannel::Stable,
        os: "macos".to_string(),
        arch: "aarch64".to_string(),
        can_self_update: false,
        trust: UpdateTrustPolicy::with_keys(vec![pub_key]),
        endpoints: UpdateEndpoints {
            web_base: stable_server.base_url.clone(),
            api_base: stable_server.base_url.clone(),
            manifest_asset: "latest.json".to_string(),
        },
        state_file: None,
        timeout: Duration::from_secs(5),
    };
    let err = check_for_updates(&stable_req).unwrap_err();
    assert_eq!(err.kind, UpdateErrorKind::Verification);

    // 2. Prerelease channel discovers the newest non-draft release attaching latest.json via API.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let pre_manifest = build_and_sign_manifest(
        &sample_build_input(
            "0.2.0-beta.2",
            "prerelease",
            31,
            &format!("{base}/releases/download/v0.2.0-beta.2"),
        ),
        &key,
    )
    .unwrap();
    let api_response = serde_json::json!([
        {
            "tag_name": "v0.3.0-draft.1",
            "draft": true,
            "prerelease": true,
            "assets": [{ "name": "latest.json", "browser_download_url": format!("{base}/draft/latest.json") }]
        },
        {
            "tag_name": "v0.2.0-rc.1",
            "draft": false,
            "prerelease": true,
            "assets": [{ "name": "latest.json", "browser_download_url": "ftp://example.com/latest.json" }]
        },
        {
            "tag_name": "v0.2.0-beta.2",
            "draft": false,
            "prerelease": true,
            "assets": [{ "name": "latest.json", "browser_download_url": format!("{base}/v0.2.0-beta.2/latest.json") }]
        }
    ])
    .to_string();

    let bg = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let path = req_str
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let body = if path.starts_with("/releases?") {
                &api_response
            } else if path == "/v0.2.0-beta.2/latest.json" {
                &pre_manifest
            } else {
                panic!("unexpected path: {path}");
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });

    let pre_req = UpdateCheckRequest {
        product: UpdateProduct::Gui,
        current_version: "0.2.0-beta.1".to_string(),
        channel: UpdateChannel::Prerelease,
        os: "macos".to_string(),
        arch: "aarch64".to_string(),
        can_self_update: false,
        trust: UpdateTrustPolicy::with_keys(vec![pub_key]),
        endpoints: UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
            manifest_asset: "latest.json".to_string(),
        },
        state_file: None,
        timeout: Duration::from_secs(5),
    };
    let outcome = check_for_updates(&pre_req).expect("prerelease check succeeds");
    bg.join().unwrap();
    match outcome {
        UpdateCheckOutcome::Available(up) => {
            assert_eq!(up.version, "0.2.0-beta.2");
            assert_eq!(up.channel, "prerelease");
        }
        other => panic!("expected Available, got {other:?}"),
    }
}

#[test]
fn offline_timeout_and_oversized_manifest_fail_cleanly() {
    let key = test_secret(0x77);
    let pub_key = public_key_from_secret(&key);

    // 1. Offline / closed loopback port.
    let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);
    let offline_req = UpdateCheckRequest {
        product: UpdateProduct::Cli,
        current_version: "0.1.0".to_string(),
        channel: UpdateChannel::Stable,
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        can_self_update: false,
        trust: UpdateTrustPolicy::with_keys(vec![pub_key]),
        endpoints: UpdateEndpoints {
            web_base: format!("http://127.0.0.1:{closed_port}"),
            api_base: format!("http://127.0.0.1:{closed_port}"),
            manifest_asset: "latest.json".to_string(),
        },
        state_file: None,
        timeout: Duration::from_secs(2),
    };
    let err = check_for_updates(&offline_req).unwrap_err();
    assert_eq!(err.kind, UpdateErrorKind::Network);

    // 2. Timeout.
    let slow_server =
        LoopbackServer::start(1, |_| (200, "{}".to_string(), Duration::from_millis(800)));
    let timeout_req = UpdateCheckRequest {
        endpoints: UpdateEndpoints {
            web_base: slow_server.base_url.clone(),
            api_base: slow_server.base_url.clone(),
            manifest_asset: "latest.json".to_string(),
        },
        timeout: Duration::from_millis(120),
        ..offline_req.clone()
    };
    let err = check_for_updates(&timeout_req).unwrap_err();
    assert_eq!(err.kind, UpdateErrorKind::Network);
    assert!(err.message.contains("timed out"), "{}", err.message);

    // 3. Oversized manifest (> 256 KiB).
    let huge = "x".repeat(MAX_MANIFEST_BYTES + 16);
    let huge_server = LoopbackServer::start(1, move |_| (200, huge.clone(), Duration::ZERO));
    let huge_req = UpdateCheckRequest {
        endpoints: UpdateEndpoints {
            web_base: huge_server.base_url.clone(),
            api_base: huge_server.base_url.clone(),
            manifest_asset: "latest.json".to_string(),
        },
        timeout: Duration::from_secs(5),
        ..offline_req
    };
    let err = check_for_updates(&huge_req).unwrap_err();
    assert_eq!(err.kind, UpdateErrorKind::Format);
    assert!(err.message.contains("exceeds maximum"), "{}", err.message);
}

#[test]
fn semver_comparison_handles_stable_and_prerelease() {
    assert_eq!(
        compare_semver("0.2.0", "0.1.0"),
        Some(std::cmp::Ordering::Greater)
    );
    assert_eq!(
        compare_semver("v0.2.0", "0.2.0"),
        Some(std::cmp::Ordering::Equal)
    );
    assert_eq!(
        compare_semver("0.2.0", "0.2.0-rc.1"),
        Some(std::cmp::Ordering::Greater)
    );
    assert_eq!(
        compare_semver("0.2.0-rc.2", "0.2.0-rc.1"),
        Some(std::cmp::Ordering::Greater)
    );
    assert_eq!(
        compare_semver("0.2.0-beta.10", "0.2.0-beta.2"),
        Some(std::cmp::Ordering::Greater)
    );
    assert!(is_prerelease("0.2.0-alpha.1"));
    assert!(!is_prerelease("0.2.0"));
}

#[test]
fn update_check_run_delivers_answer_and_wakes_caller() {
    let key = test_secret(0x88);
    let pub_key = public_key_from_secret(&key);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let json = build_and_sign_manifest(
        &sample_build_input(
            "0.2.0",
            "stable",
            5,
            &format!("{base}/releases/download/v0.2.0"),
        ),
        &key,
    )
    .unwrap();
    let bg = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
            json.len()
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });
    let woke = Arc::new(AtomicUsize::new(0));
    let woke_cb = Arc::clone(&woke);
    let run = UpdateCheckRun::start(
        7,
        UpdateCheckRequest {
            product: UpdateProduct::Cli,
            current_version: "0.2.0".to_string(),
            channel: UpdateChannel::Stable,
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            can_self_update: false,
            trust: UpdateTrustPolicy::with_keys(vec![pub_key]),
            endpoints: UpdateEndpoints {
                web_base: base.clone(),
                api_base: base,
                manifest_asset: "latest.json".to_string(),
            },
            state_file: None,
            timeout: Duration::from_secs(5),
        },
        Some(Box::new(move || {
            woke_cb.fetch_add(1, AtomicOrdering::SeqCst);
        })),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let event = loop {
        if let Some(ev) = run.try_recv() {
            break ev;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "UpdateCheckRun timed out"
        );
        thread::sleep(Duration::from_millis(10));
    };
    bg.join().unwrap();
    assert_eq!(event.seq, 7);
    assert_eq!(
        event.result.unwrap(),
        UpdateCheckOutcome::UpToDate {
            current_version: "0.2.0".to_string(),
            latest_version: "0.2.0".to_string(),
        }
    );
    // Allow notify callback to finish on the worker thread.
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while woke.load(AtomicOrdering::SeqCst) == 0 && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(woke.load(AtomicOrdering::SeqCst), 1);
}

fn loopback_request(
    base_url: &str,
    channel: UpdateChannel,
    pub_key: [u8; 32],
) -> UpdateCheckRequest {
    UpdateCheckRequest {
        product: UpdateProduct::Cli,
        current_version: "0.1.0-alpha.5".to_string(),
        channel,
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        can_self_update: false,
        trust: UpdateTrustPolicy::with_keys(vec![pub_key]),
        endpoints: UpdateEndpoints {
            web_base: base_url.to_string(),
            api_base: base_url.to_string(),
            manifest_asset: "latest.json".to_string(),
        },
        state_file: None,
        timeout: Duration::from_secs(5),
    }
}

#[test]
fn stable_channel_without_a_stable_release_is_no_failure() {
    let pub_key = public_key_from_secret(&test_secret(0x91));
    let server = LoopbackServer::start(1, |path| {
        assert_eq!(path, "/releases/latest/download/latest.json");
        (404, "Not Found".to_string(), Duration::ZERO)
    });
    let outcome = check_for_updates(&loopback_request(
        &server.base_url,
        UpdateChannel::Stable,
        pub_key,
    ))
    .expect("a missing stable release is an answer, not an error");
    assert_eq!(
        outcome,
        UpdateCheckOutcome::NoStableRelease {
            current_version: "0.1.0-alpha.5".to_string(),
        }
    );

    let status = UpdateStatus::from_outcome(outcome);
    assert!(!status.is_busy());
    let line = status.status_line();
    assert!(
        line.starts_with("There is no stable release yet."),
        "{line}"
    );
    assert!(line.contains("Release channel"), "{line}");
    assert!(line.contains("Prerelease"), "{line}");
    assert!(!line.contains("failed"), "{line}");
    assert!(!line.contains("http"), "shipped text never links: {line}");
    assert!(NO_STABLE_RELEASE_CLI_HINT.contains("--channel prerelease"));
}

#[test]
fn a_missing_manifest_on_the_prerelease_channel_is_still_an_error() {
    let pub_key = public_key_from_secret(&test_secret(0x92));
    // A listing without any release that has a manifest.
    let server = LoopbackServer::start(1, |path| {
        assert!(path.starts_with("/releases?"), "{path}");
        (200, "[]".to_string(), Duration::ZERO)
    });
    let err = check_for_updates(&loopback_request(
        &server.base_url,
        UpdateChannel::Prerelease,
        pub_key,
    ))
    .unwrap_err();
    assert_eq!(err.kind, UpdateErrorKind::Format, "{}", err.message);
    assert!(
        err.message.contains("No published release"),
        "{}",
        err.message
    );

    // A listing that names a manifest the server no longer has.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let listing = serde_json::json!([{
        "tag_name": "v0.1.0-alpha.6",
        "draft": false,
        "prerelease": true,
        "assets": [{ "name": "latest.json", "browser_download_url": format!("{base}/gone/latest.json") }]
    }])
    .to_string();
    let bg = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = if req.starts_with("GET /releases?") {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{listing}",
                    listing.len()
                )
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_string()
            };
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });
    let err = check_for_updates(&loopback_request(&base, UpdateChannel::Prerelease, pub_key))
        .unwrap_err();
    bg.join().unwrap();
    assert_eq!(err.kind, UpdateErrorKind::Network);
    assert!(err.message.contains("latest.json"), "{}", err.message);
}

#[test]
fn a_server_error_on_the_stable_channel_is_still_an_error() {
    let pub_key = public_key_from_secret(&test_secret(0x93));
    let server = LoopbackServer::start(1, |_| (500, String::new(), Duration::ZERO));
    let err = check_for_updates(&loopback_request(
        &server.base_url,
        UpdateChannel::Stable,
        pub_key,
    ))
    .unwrap_err();
    assert_eq!(err.kind, UpdateErrorKind::Network);
    assert!(err.message.contains("HTTP 500"), "{}", err.message);
}

#[test]
fn a_build_without_keys_never_reports_no_stable_release() {
    // The trust root is checked before anything is fetched, so an unsigned build still says why
    // it cannot check rather than looking like a channel without releases.
    let server = LoopbackServer::start(1, |_| (404, String::new(), Duration::ZERO));
    let req = UpdateCheckRequest {
        trust: UpdateTrustPolicy::with_keys(Vec::new()),
        ..loopback_request(
            &server.base_url,
            UpdateChannel::Stable,
            public_key_from_secret(&test_secret(0x94)),
        )
    };
    let err = check_for_updates(&req).unwrap_err();
    assert_eq!(err.kind, UpdateErrorKind::Unsupported);
}

#[test]
fn embedded_key_check_names_what_a_build_is_missing() {
    let a = public_key_from_secret(&test_secret(0xa1));
    let b = public_key_from_secret(&test_secret(0xa2));
    let a64 = encode_base64(&a);
    let b64 = encode_base64(&b);

    assert_eq!(trust::check_keys_present(&[a, b], &a64).unwrap(), 2);
    assert_eq!(
        trust::check_keys_present(&[a, b], &format!("{a64}, {b64}\n")).unwrap(),
        2
    );

    let none = trust::check_keys_present(&[], &a64).unwrap_err();
    assert_eq!(none.kind, UpdateErrorKind::Unsupported);
    assert!(none.message.contains("No release signing public keys"));

    let missing = trust::check_keys_present(&[a], &format!("{a64},{b64}")).unwrap_err();
    assert_eq!(missing.kind, UpdateErrorKind::Unsupported);
    assert!(missing.message.contains(&b64), "{}", missing.message);
    assert!(!missing.message.contains(&a64), "{}", missing.message);

    let empty = trust::check_keys_present(&[a], " , ").unwrap_err();
    assert_eq!(empty.kind, UpdateErrorKind::Format);
    assert!(trust::check_keys_present(&[a], "not-a-key").is_err());
}

/// Answers each connection with the next of `answers`, whose pieces are sent `pause` apart, and
/// gives back what was asked.
fn raw_server(
    answers: Vec<Vec<Vec<u8>>>,
    pause: Duration,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("local_addr"));
    let server = thread::spawn(move || {
        let mut asked = Vec::new();
        for pieces in answers {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            asked.push(String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase());
            for (i, piece) in pieces.iter().enumerate() {
                if i > 0 {
                    thread::sleep(pause);
                }
                if stream
                    .write_all(piece)
                    .and_then(|()| stream.flush())
                    .is_err()
                {
                    break;
                }
            }
        }
        asked
    });
    (base, server)
}

fn body_of(answer: super::UpdateResponse) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut body = answer.body;
    body.read_to_end(&mut bytes).map(|_| bytes)
}

#[test]
fn the_updater_gets_every_answer_as_the_server_gave_it() {
    let (base, server) = raw_server(
        vec![
            vec![b"HTTP/1.1 200 OK\r\nETag: \"a1\"\r\nContent-Length: 5\r\nConnection: close\r\n\r\nbytes".to_vec()],
            vec![b"HTTP/1.1 304 Not Modified\r\nETag: \"a1\"\r\nConnection: close\r\n\r\n".to_vec()],
            vec![b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()],
        ],
        Duration::ZERO,
    );
    let http = UpdateHttp::new().unwrap();
    let minute = Duration::from_secs(60);
    let headers = [
        ("User-Agent".to_string(), "GlintDiff/1".to_string()),
        ("If-None-Match".to_string(), "\"a1\"".to_string()),
    ];
    let url = format!("{base}/latest.json");

    let first = http.get(&url, &headers[..1], minute).unwrap();
    assert_eq!(first.status, 200);
    assert!(
        first
            .headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("etag") && value == "\"a1\"")
    );
    assert_eq!(body_of(first).unwrap(), b"bytes");
    assert_eq!(http.get(&url, &headers, minute).unwrap().status, 304);
    assert_eq!(http.get(&url, &[], minute).unwrap().status, 404);

    let asked = server.join().unwrap();
    assert!(
        asked[0].contains("user-agent: glintdiff/1\r\n"),
        "{}",
        asked[0]
    );
    assert!(
        asked[1].contains("if-none-match: \"a1\"\r\n"),
        "{}",
        asked[1]
    );
}

#[test]
fn the_updater_is_refused_what_a_check_is_refused() {
    let http = UpdateHttp::new().unwrap();
    let minute = Duration::from_secs(60);
    for url in [
        "http://example.com/latest.json",
        "https://user:secret@example.com/latest.json",
        "file:///etc/hosts",
        "https://example.com/a\\b",
        "",
    ] {
        let err = http.get(url, &[], minute).err().expect("refused");
        assert_eq!(err.kind, UpdateErrorKind::Verification, "{url}: {err}");
    }
    let bad_header = [("X-Test".to_string(), "a\r\nb: c".to_string())];
    assert!(
        http.get("https://example.com/", &bad_header, minute)
            .is_err()
    );

    let (base, server) = raw_server(
        vec![vec![
            b"HTTP/1.1 302 Found\r\nLocation: https://example.com/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        ]],
        Duration::ZERO,
    );
    let err = http.get(&base, &[], minute).err().expect("refused");
    assert_eq!(err.kind, UpdateErrorKind::Verification, "{err}");
    server.join().unwrap();
}

#[test]
fn a_download_outlasts_the_stall_limit_but_not_a_stall_or_its_deadline() {
    let answer = || {
        let mut pieces =
            vec![b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n".to_vec()];
        pieces.extend((0..6).map(|_| b"x".to_vec()));
        pieces
    };
    let pause = Duration::from_millis(150);
    let get = |stall: Duration, timeout: Duration| {
        let (base, server) = raw_server(vec![answer()], pause);
        let http = UpdateHttp::with_stall_timeout(stall).unwrap();
        let read = body_of(http.get(&base, &[], timeout).unwrap());
        server.join().unwrap();
        read
    };
    let minute = Duration::from_secs(60);
    // About 900 ms in all, never 600 ms without a byte.
    assert_eq!(get(Duration::from_millis(600), minute).unwrap(), b"xxxxxx");
    assert!(get(Duration::from_millis(50), minute).is_err(), "a stall");
    assert!(get(minute, Duration::from_millis(300)).is_err(), "too long");
}

#[test]
fn a_server_that_goes_quiet_is_not_waited_for_past_the_timeout() {
    let head = b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n".to_vec();
    let pause = Duration::from_millis(1500);
    for (when, pieces) in [
        ("before the answer", vec![Vec::new(), head.clone()]),
        ("before the body", vec![head, b"x".to_vec()]),
    ] {
        let (base, server) = raw_server(vec![pieces], pause);
        let http = UpdateHttp::new().unwrap();
        let begun = std::time::Instant::now();
        let read = http
            .get(&base, &[], Duration::from_millis(200))
            .map(body_of);
        let took = begun.elapsed();
        assert!(!matches!(read, Ok(Ok(_))), "{when}");
        assert!(took < Duration::from_millis(1200), "{when}: {took:?}");
        server.join().unwrap();
    }
}
