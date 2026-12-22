use super::*;
use super::package::{MAX_UPDATE_EXE_BYTES, extract_exe_from_zip};
use super::release::{GITHUB_LATEST_RELEASE_WEB_URL, GITHUB_RELEASES_API_URL};
use super::swap::cleanup_old_binaries_for;
use std::cmp::Ordering;
use std::fs;
use std::time::Duration;

#[cfg(windows)]
#[test]
fn handoff_listener_receives_ready_signal_over_user_only_pipe() {
    let token = generate_handoff_token();
    assert!(token.len() > 20, "token should carry cryptographic randomness: {token}");
    let listener = HandoffListener::start(&token).expect("create secured handoff pipe");
    let tok_send = token.clone();
    let sender = std::thread::spawn(move || signal_handoff_ready(&tok_send));
    assert!(listener.wait(Duration::from_secs(3)));
    assert!(sender.join().unwrap());
}

#[test]
fn sha256_matches_nist_standard_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn parse_sha256_extracts_matching_asset_or_bare_digest() {
    let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let other = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let multi = format!("{other}  Plume-Setup-v0.4.0.exe\n{digest}  *Plume.exe\n");
    assert_eq!(
        parse_sha256_text(&multi, Some("Plume.exe")).as_deref(),
        Some(digest)
    );
    assert_eq!(
        parse_sha256_text(&digest.to_ascii_uppercase(), Some("Plume.exe")).as_deref(),
        Some(digest)
    );
}

#[test]
fn release_parser_selects_direct_exe_and_sha256_assets_over_installer() {
    let json = br#"{
          "tag_name": "v0.4.0",
          "html_url": "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0",
          "assets": [
            {"name": "Plume-Setup-v0.4.0-x64.exe", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/setup.exe", "size": 9000000},
            {"name": "Plume.exe", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/Plume.exe", "size": 8500000},
            {"name": "Plume.exe.sha256", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/Plume.exe.sha256", "size": 76}
          ]
        }"#;
    let out = parse_github_release(200, json, "0.3.1");
    assert_eq!(
        out,
        ReleaseCheckOutcome::Available(ReleaseUpdateInfo {
            version: "0.4.0".into(),
            html_url: "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0".into(),
            exe_asset_url: Some("https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/Plume.exe".into()),
            exe_asset_name: Some("Plume.exe".into()),
            sha256_asset_url: Some("https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/Plume.exe.sha256".into()),
            expected_size: Some(8500000),
        })
    );

    // 非官方域名或危险协议必须被拒绝，html_url 回退至官方发布页
    let evil = br#"{
          "tag_name": "v0.4.0",
          "html_url": "javascript:alert(1)",
          "assets": [
            {"name": "Plume.exe", "browser_download_url": "https://evil.example/Plume.exe", "size": 8500000},
            {"name": "Plume.exe.sha256", "browser_download_url": "https://evil.example/Plume.exe.sha256", "size": 76}
          ]
        }"#;
    match parse_github_release(200, evil, "0.3.1") {
        ReleaseCheckOutcome::Available(info) => {
            assert_eq!(info.html_url, GITHUB_RELEASES_PAGE_URL);
            assert!(info.exe_asset_url.is_none());
            assert!(info.sha256_asset_url.is_none());
        }
        other => panic!("expected Available fallback, got {other:?}"),
    }

    // 若某版本仅发布了 Setup 安装器，不误识别为直接热更新 exe，平滑退化为下载页
    let setup_only = br#"{
          "tag_name": "v0.4.0",
          "html_url": "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0",
          "assets": [
            {"name": "Plume-Setup-v0.4.0-x64.exe", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/setup.exe"}
          ]
        }"#;
    let out2 = parse_github_release(200, setup_only, "0.3.1");
    match out2 {
        ReleaseCheckOutcome::Available(info) => {
            assert!(info.exe_asset_url.is_none());
        }
        other => panic!("expected Available, got {other:?}"),
    }
}

#[test]
fn atomic_swap_guard_swaps_and_rolls_back_cleanly() {
    let dir = std::env::temp_dir().join(format!("plume-swap-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let cur = dir.join("Plume.exe");
    let staged = dir.join("Plume.exe.new");
    fs::write(&cur, b"MZ-old-binary").unwrap();
    fs::write(&staged, b"MZ-new-binary").unwrap();

    let backup = {
        let guard = SwapGuard::swap(&cur, &staged).unwrap();
        assert_eq!(fs::read(&cur).unwrap(), b"MZ-new-binary");
        assert_eq!(fs::read(guard.backup_path()).unwrap(), b"MZ-old-binary");
        // 未 commit 离开作用域 → 自动回滚
        guard.backup_path().to_path_buf()
    };
    assert_eq!(fs::read(&cur).unwrap(), b"MZ-old-binary");
    assert!(!backup.exists());

    // commit 后保留新二进制
    fs::write(&staged, b"MZ-v2-binary").unwrap();
    let backup = {
        let mut guard = SwapGuard::swap(&cur, &staged).unwrap();
        guard.commit();
        guard.backup_path().to_path_buf()
    };
    assert_eq!(fs::read(&cur).unwrap(), b"MZ-v2-binary");
    assert_eq!(fs::read(&backup).unwrap(), b"MZ-old-binary");
    let _ = fs::remove_dir_all(&dir);
}

/// 上一次的备份还被常驻的 `Plume.exe mcp` 占着（不能删、不能覆盖）时，热更新照样成功；
/// 启动清理删掉能删的，删不掉的留着。
#[cfg(windows)]
#[test]
fn swap_succeeds_while_an_old_backup_is_still_in_use() {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_SHARE_READ: u32 = 1;
    let dir = std::env::temp_dir().join(format!("plume-swap-busy-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let cur = dir.join("Plume.exe");
    let staged = dir.join("Plume.exe.new");
    let legacy = dir.join("Plume.exe.old");
    let stale = dir.join("Plume.exe.old.1.2");
    fs::write(&cur, b"MZ-v1").unwrap();
    fs::write(&legacy, b"MZ-v0").unwrap();
    fs::write(&stale, b"MZ-v0b").unwrap();
    let failed = dir.join("Plume.exe.failed.42");
    fs::write(&failed, b"MZ-broken").unwrap();
    fs::write(dir.join("Plume.exe.new.9"), b"staging").unwrap();
    // 模拟运行中的旧 exe：不允许删除
    let busy = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&legacy).unwrap();
    assert!(fs::remove_file(&legacy).is_err());

    fs::write(&staged, b"MZ-v2").unwrap();
    let backup = {
        let mut guard = SwapGuard::swap(&cur, &staged).expect("swap must not depend on the old backup");
        guard.commit();
        guard.backup_path().to_path_buf()
    };
    assert_eq!(fs::read(&cur).unwrap(), b"MZ-v2");
    assert_eq!(fs::read(&backup).unwrap(), b"MZ-v1");

    cleanup_old_binaries_for(&cur);
    assert!(legacy.exists(), "a backup still in use stays");
    assert!(!stale.exists());
    assert!(!failed.exists(), "stale rollback .failed.* binary must be cleaned up");
    assert!(!backup.exists());
    assert!(cur.exists());
    assert!(dir.join("Plume.exe.new.9").exists(), "other files are left alone");
    drop(busy);
    cleanup_old_binaries_for(&cur);
    assert!(!legacy.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn handoff_snapshot_roundtrips_unsaved_tabs_and_removes_file() {
    let snap = HotHandoffSnapshot {
        schema_version: HotHandoffSnapshot::CURRENT_SCHEMA,
        from_version: "0.3.1".into(),
        to_version: "0.4.0".into(),
        tabs: vec![
            HandoffTabSnapshot {
                file_path: Some("C:/notes/a.md".into()),
                content: "# Unsaved draft\n\nhello[^1]\n\n[^1]: note".into(),
                dirty: true,
                bom: false,
                crlf: true,
                encoding: Default::default(),
                cursor_block: 1,
                cursor_offset: 5,
                scroll_y: -120.5,
                source_mode: false,
                untitled_id: None,
            },
            HandoffTabSnapshot {
                file_path: None,
                content: "Scratch pad".into(),
                dirty: true,
                bom: false,
                crlf: false,
                encoding: Default::default(),
                cursor_block: 0,
                cursor_offset: 4,
                scroll_y: 0.0,
                source_mode: true,
                untitled_id: None,
            },
        ],
        active_tab: 0,
        show_home: false,
        home_settings_open: false,
        settings_page: "about".into(),
        sidebar_open: true,
        sidebar_files_tab: true,
        folder_root: Some("C:/notes".into()),
        window: Some(HandoffWindowGeometry {
            x: 100.0,
            y: 80.0,
            width: 1360.0,
            height: 880.0,
            maximized: false,
        }),
    };
    let path = save_handoff_snapshot(&snap).expect("save snapshot");
    assert!(path.exists());
    let loaded = load_and_remove_handoff_snapshot(&path).expect("load snapshot");
    assert_eq!(loaded, snap);
    assert!(!path.exists(), "snapshot must be removed immediately after load");

    // 数据目录外或非 hot-handoff-*.json 的文件绝不能被读取或删除
    let outside = std::env::temp_dir().join(format!("plume-unrelated-handoff-{}.json", std::process::id()));
    fs::write(&outside, b"important user file").unwrap();
    assert!(load_and_remove_handoff_snapshot(&outside).is_none());
    assert!(outside.exists(), "must never delete files outside Plume data_dir");
    let _ = fs::remove_file(&outside);
}

#[test]
fn sha256_asset_selection_prefers_exact_exe_hash_and_rejects_mismatched_file() {
    let body = serde_json::json!({
        "tag_name": "v1.0.0",
        "html_url": "https://github.com/AlphaBrock/Plume/releases/tag/v1.0.0",
        "body": "notes",
        "assets": [
            {
                "name": "Plume-Setup-v1.0.0.exe",
                "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume-Setup-v1.0.0.exe",
                "size": 1000
            },
            {
                "name": "Plume-Setup-v1.0.0.exe.sha256",
                "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume-Setup-v1.0.0.exe.sha256",
                "size": 80
            },
            {
                "name": "Plume.exe",
                "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume.exe",
                "size": 900
            },
            {
                "name": "Plume.exe.sha256",
                "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume.exe.sha256",
                "size": 80
            }
        ]
    })
    .to_string();
    let ReleaseCheckOutcome::Available(info) =
        parse_github_release(200, body.as_bytes(), "0.4.1")
    else {
        panic!("expected Available");
    };
    assert_eq!(info.exe_asset_name.as_deref(), Some("Plume.exe"));
    assert_eq!(
        info.sha256_asset_url.as_deref(),
        Some("https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume.exe.sha256"),
        "must never select installer's .sha256 for portable Plume.exe"
    );

    let other_only = format!("{}  Plume-Setup-v1.0.0.exe\n", "a".repeat(64));
    assert_eq!(
        parse_sha256_text(&other_only, Some("Plume.exe")),
        None,
        "must not fall back to another file's hash"
    );
    let bare_hash = format!("{}\n", "b".repeat(64));
    assert_eq!(parse_sha256_text(&bare_hash, Some("Plume.exe")), Some("b".repeat(64)));
}

#[test]
fn update_check_bypasses_github_api_403_rate_limit_via_web_endpoints() {
    let mut requested_urls = Vec::new();
    let outcome = check_github_release_update("0.4.1", |url, headers| {
        requested_urls.push(url.to_string());
        if url == GITHUB_LATEST_RELEASE_WEB_URL {
            assert!(headers.contains(&("Accept", "application/json")));
            return Ok((
                200,
                br#"{"id":471106528,"tag_name":"v0.4.2","update_url":"/AlphaBrock/Plume/releases/tag/v0.4.2"}"#
                    .to_vec(),
            ));
        }
        if url == "https://github.com/AlphaBrock/Plume/releases/expanded_assets/v0.4.2" {
            let html = r#"
                    <li><a href="/AlphaBrock/Plume/releases/download/v0.4.2/Plume-Setup-0.4.2-x64.exe">Setup</a></li>
                    <li><a href="/AlphaBrock/Plume/releases/download/v0.4.2/Plume.exe">Plume.exe</a></li>
                    <li><a href="/AlphaBrock/Plume/releases/download/v0.4.2/Plume.exe.sha256">sha</a></li>
                    <li><a href="https://evil.example.com/Plume.exe">ignore external</a></li>
                "#;
            return Ok((200, html.as_bytes().to_vec()));
        }
        // 模拟 api.github.com 彻底返回 403 限流
        Ok((
            403,
            br#"{"message":"API rate limit exceeded for 1.2.3.4."}"#.to_vec(),
        ))
    });

    assert_eq!(
        outcome,
        ReleaseCheckOutcome::Available(ReleaseUpdateInfo {
            version: "0.4.2".into(),
            html_url: "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.2".into(),
            exe_asset_url: Some(
                "https://github.com/AlphaBrock/Plume/releases/download/v0.4.2/Plume.exe".into()
            ),
            exe_asset_name: Some("Plume.exe".into()),
            sha256_asset_url: Some(
                "https://github.com/AlphaBrock/Plume/releases/download/v0.4.2/Plume.exe.sha256"
                    .into()
            ),
            expected_size: None,
        })
    );
    assert!(
        requested_urls.iter().all(|u| !u.contains("api.github.com")),
        "web channel must succeed without ever touching rate-limited api.github.com: {requested_urls:?}"
    );
}

#[test]
fn update_check_up_to_date_uses_single_web_request_and_falls_back_cleanly() {
    // 1. 已是最新版本：仅 1 次网页 JSON 请求即返回 UpToDate，零 API 消耗
    let mut calls = 0usize;
    let up_to_date = check_github_release_update("0.4.2", |url, _| {
        calls += 1;
        assert_eq!(url, GITHUB_LATEST_RELEASE_WEB_URL);
        Ok((200, br#"{"tag_name":"v0.4.2"}"#.to_vec()))
    });
    assert_eq!(up_to_date, ReleaseCheckOutcome::UpToDate);
    assert_eq!(calls, 1);

    // 2. 网页通道异常时回退 api.github.com 并携带标准 GitHub API 请求头
    let fallback_ok = check_github_release_update("0.4.1", |url, headers| {
        if url == GITHUB_LATEST_RELEASE_WEB_URL {
            return Err("web temporarily unreachable".into());
        }
        assert_eq!(url, GITHUB_RELEASES_API_URL);
        assert!(headers.contains(&("Accept", "application/vnd.github+json")));
        Ok((
            200,
            br#"{"tag_name":"v0.4.2","html_url":"https://github.com/AlphaBrock/Plume/releases/tag/v0.4.2","assets":[]}"#
                .to_vec(),
        ))
    });
    assert!(matches!(
        fallback_ok,
        ReleaseCheckOutcome::Available(ReleaseUpdateInfo { version, .. }) if version == "0.4.2"
    ));

    // 3. 两侧均遭遇 403 限流时，透出具体原因而非裸 HTTP 403
    let both_403 = check_github_release_update("0.4.1", |_, _| {
        Ok((
            403,
            br#"{"message":"API rate limit exceeded for 203.0.113.1. (But here's the good news...)"}"#
                .to_vec(),
        ))
    });
    assert_eq!(
        both_403,
        ReleaseCheckOutcome::Failed("HTTP 403 (API rate limit exceeded for 203.0.113.1)".into())
    );
}

#[cfg(windows)]
#[test]
#[ignore = "requires live internet access to github.com"]
fn live_winhttp_update_check_detects_release_without_api() {
    let mut urls = Vec::new();
    let res = check_github_release_update("0.0.1", |url, headers| {
        urls.push(url.to_string());
        crate::platform::fetch_url_bytes_with_headers(url, "GET", headers)
            .map(|(status, _, body)| (status, body))
            .map_err(|e| e.to_string())
    });
    println!("live check urls={urls:?} res={res:?}");
    let ReleaseCheckOutcome::Available(info) = res else {
        panic!("expected Available from live github.com, got {res:?}");
    };
    assert!(compare_semver(&info.version, "0.4.0") == Some(Ordering::Greater));
    assert_eq!(info.exe_asset_name.as_deref(), Some("Plume.exe"));
    assert!(
        info.exe_asset_url
            .as_deref()
            .is_some_and(|u| u.starts_with("https://github.com/AlphaBrock/Plume/releases/download/") && u.ends_with("/Plume.exe")),
        "unexpected exe_asset_url: {:?}",
        info.exe_asset_url
    );
    assert!(
        info.sha256_asset_url
            .as_deref()
            .is_some_and(|u| u.ends_with("/Plume.exe.sha256")),
        "unexpected sha256_asset_url: {:?}",
        info.sha256_asset_url
    );
    assert!(
        urls.iter().all(|u| !u.contains("api.github.com")),
        "live WinHTTP check must succeed via github.com without touching api.github.com: {urls:?}"
    );
}

fn fake_exe(len: usize) -> Vec<u8> {
    let mut exe = b"MZ".to_vec();
    exe.extend((0..len).map(|i| (i * 31 % 251) as u8));
    exe
}

#[test]
fn zip_extraction_finds_plume_exe_in_stored_and_deflated_entries() {
    use crate::export::docx::zip_writer::ZipWriter;
    let exe = fake_exe(200_000);

    let mut deflated = ZipWriter::new();
    deflated.add_deflated("README.txt", b"hello");
    deflated.add_deflated("Plume-0.5.1/Plume.exe", &exe);
    assert_eq!(extract_exe_from_zip(&deflated.finish(), MAX_UPDATE_EXE_BYTES).unwrap(), exe);

    let mut stored = ZipWriter::new();
    stored.add_stored("plume.EXE", &exe);
    assert_eq!(extract_exe_from_zip(&stored.finish(), MAX_UPDATE_EXE_BYTES).unwrap(), exe);
}

#[test]
fn zip_extraction_rejects_missing_oversized_and_corrupt_archives() {
    use crate::export::docx::zip_writer::ZipWriter;
    let exe = fake_exe(4096);

    let mut other = ZipWriter::new();
    other.add_deflated("Other.exe", &exe);
    assert!(extract_exe_from_zip(&other.finish(), MAX_UPDATE_EXE_BYTES).is_err());

    let mut ok = ZipWriter::new();
    ok.add_stored("Plume.exe", &exe);
    let bytes = ok.finish();
    assert!(extract_exe_from_zip(&bytes, 1024).is_err());

    // 改坏一个数据字节：CRC-32 必须拦下
    let mut corrupt = bytes.clone();
    let data_at = 30 + "Plume.exe".len() + 100;
    corrupt[data_at] ^= 0xFF;
    assert!(extract_exe_from_zip(&corrupt, MAX_UPDATE_EXE_BYTES).is_err());

    assert!(extract_exe_from_zip(b"not a zip at all, definitely not", MAX_UPDATE_EXE_BYTES).is_err());
}

#[test]
fn unpack_checks_zip_digest_then_extracted_pe() {
    use crate::export::docx::zip_writer::ZipWriter;
    let exe = fake_exe(4096);
    let mut w = ZipWriter::new();
    w.add_deflated("Plume.exe", &exe);
    let zip = w.finish();
    let digest = sha256_hex(&zip);
    let name = Some("Plume-0.5.1-windows-x64.zip");

    assert_eq!(unpack_downloaded_update(zip.clone(), name, Some(&digest)).unwrap(), exe);
    assert!(unpack_downloaded_update(zip.clone(), name, Some(&sha256_hex(&exe))).is_err());

    let mut not_pe = ZipWriter::new();
    not_pe.add_deflated("Plume.exe", &[0u8; 4096]);
    assert!(unpack_downloaded_update(not_pe.finish(), name, None).is_err());

    // 旧版 Release 的裸 exe 资产照常通过
    assert_eq!(unpack_downloaded_update(exe.clone(), Some("Plume.exe"), None).unwrap(), exe);
}

#[test]
fn release_parser_prefers_zip_package_and_its_checksum_line() {
    let json = br#"{
          "tag_name": "v0.5.1",
          "html_url": "https://github.com/AlphaBrock/Plume/releases/tag/v0.5.1",
          "assets": [
            {"name": "Plume-Setup-0.5.1-x64.exe", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/setup.exe", "size": 15000000},
            {"name": "Plume-0.5.1-windows-x64.zip", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/p.zip", "size": 19000000},
            {"name": "Plume-0.5.1-windows-x64.zip.sha256", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/p.zip.sha256", "size": 96},
            {"name": "SHA256SUMS.txt", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/SHA256SUMS.txt", "size": 300}
          ]
        }"#;
    match parse_github_release(200, json, "0.5.0") {
        ReleaseCheckOutcome::Available(info) => {
            assert_eq!(info.exe_asset_name.as_deref(), Some("Plume-0.5.1-windows-x64.zip"));
            assert_eq!(
                info.sha256_asset_url.as_deref(),
                Some("https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/p.zip.sha256")
            );
            assert_eq!(info.expected_size, Some(19000000));
        }
        other => panic!("expected Available, got {other:?}"),
    }

    let zip_digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let exe_digest = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let sums = format!(
        "{exe_digest}  Plume-Setup-0.5.1-x64.exe\n{zip_digest}  Plume-0.5.1-windows-x64.zip\n{exe_digest}  Plume.exe\n"
    );
    assert_eq!(
        parse_sha256_text(&sums, Some("Plume-0.5.1-windows-x64.zip")).as_deref(),
        Some(zip_digest)
    );
}

#[test]
fn web_channel_picks_zip_only_release_without_touching_api() {
    let mut requested_urls = Vec::new();
    let outcome = check_github_release_update("0.5.0", |url, _| {
        requested_urls.push(url.to_string());
        if url == GITHUB_LATEST_RELEASE_WEB_URL {
            return Ok((200, br#"{"tag_name":"v0.5.1"}"#.to_vec()));
        }
        if url == "https://github.com/AlphaBrock/Plume/releases/expanded_assets/v0.5.1" {
            let html = r#"
                    <a href="/AlphaBrock/Plume/releases/download/v0.5.1/Plume-Setup-0.5.1-x64.exe">Setup</a>
                    <a href="/AlphaBrock/Plume/releases/download/v0.5.1/Plume-0.5.1-windows-x64.zip">zip</a>
                    <a href="/AlphaBrock/Plume/releases/download/v0.5.1/Plume-0.5.1-windows-x64.zip.sha256">sha</a>
                    <a href="/AlphaBrock/Plume/releases/download/v0.5.1/SHA256SUMS.txt">sums</a>
                "#;
            return Ok((200, html.as_bytes().to_vec()));
        }
        Ok((403, br#"{"message":"API rate limit exceeded"}"#.to_vec()))
    });
    let base = "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1";
    match outcome {
        ReleaseCheckOutcome::Available(info) => {
            assert_eq!(
                info.exe_asset_url.as_deref(),
                Some(format!("{base}/Plume-0.5.1-windows-x64.zip").as_str())
            );
            assert_eq!(
                info.sha256_asset_url.as_deref(),
                Some(format!("{base}/Plume-0.5.1-windows-x64.zip.sha256").as_str())
            );
        }
        other => panic!("expected Available, got {other:?}"),
    }
    assert!(requested_urls.iter().all(|u| !u.contains("api.github.com")), "{requested_urls:?}");
}

/// 手动校验发版工作流真实产出的 zip：`PLUME_UPDATE_ZIP=<path> cargo test -- --ignored real_release_zip`
#[test]
#[ignore]
fn real_release_zip_extracts() {
    let path = std::env::var("PLUME_UPDATE_ZIP").expect("set PLUME_UPDATE_ZIP");
    let zip = std::fs::read(&path).unwrap();
    let exe = unpack_downloaded_update(zip, Some("Plume-0.0.0-windows-x64.zip"), None).unwrap();
    if let Ok(expect) = std::env::var("PLUME_UPDATE_EXE") {
        assert_eq!(exe, std::fs::read(expect).unwrap());
    }
}
