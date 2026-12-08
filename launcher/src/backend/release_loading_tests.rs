use super::*;
use std::cell::RefCell;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn fixture() -> String {
    let mut list: Vec<_> = (1..=99)
        .map(|i| {
            serde_json::json!({
                "tag_name": format!("v2026.10.14.{i}"),
                "name": format!("Build {i}"), "body": "Release notes\r\n".repeat(256),
                "published_at": "2026-10-14T12:00:00Z", "draft": i == 99,
                "assets": [{"name": ASSET.unwrap_or("unsupported"),
                    "browser_download_url": "https://example.test/game", "size": 12345}]
            })
        })
        .collect();
    list.push(serde_json::json!({
        "tag_name": "launcher@99.0.0", "name": "Launcher", "body": "Notes",
        "assets": [{"name": LAUNCHER_ASSET.unwrap_or("unsupported"),
            "browser_download_url": "https://example.test/launcher", "size": 6789}]
    }));
    serde_json::to_string(&list).unwrap()
}

fn installed_fixture() -> Vec<String> {
    vec!["v2026.10.14.50".into()]
}

// The former startup paths: each decodes its own response; the update path parses games again.
fn baseline(load: impl Fn() -> Result<serde_json::Value, String>) -> (Vec<Release>, Updates) {
    let releases = parse_releases(&load().unwrap(), ASSET, is_game_tag);
    let list = load().unwrap();
    let updates = Updates {
        horizon: horizon_update(
            &parse_releases(&list, ASSET, is_game_tag),
            &installed_fixture(),
        ),
        launcher: launcher_update(&parse_releases(&list, LAUNCHER_ASSET, is_launcher_tag)),
    };
    (releases, updates)
}

/// The startup path under test: the game list from `load`, the launchers from their own list
/// (the fork's, a separate request in production).
fn shared(
    load: impl FnOnce() -> Result<serde_json::Value, String>,
    launcher_list: &serde_json::Value,
) -> (Vec<Release>, Updates) {
    let mut releases = None;
    let updates = releases_and_updates_with(
        load,
        installed_fixture,
        || parse_releases(launcher_list, LAUNCHER_ASSET, is_launcher_tag),
        |r| releases = Some(r.unwrap()),
    )
    .unwrap();
    (releases.unwrap(), updates)
}

#[test]
fn one_response_preserves_both_startup_results() {
    let text = fixture();
    let launcher_list: serde_json::Value = serde_json::from_str(&text).unwrap();
    let requests = AtomicUsize::new(0);
    let load = || {
        requests.fetch_add(1, Ordering::Relaxed);
        Ok(serde_json::from_str(&text).unwrap())
    };
    let old = baseline(load);
    assert_eq!(requests.swap(0, Ordering::Relaxed), 2);
    let new = shared(load, &launcher_list);
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    assert_eq!(
        serde_json::to_value(old).unwrap(),
        serde_json::to_value(new).unwrap()
    );
}

#[test]
fn errors_reach_releases_and_updates_without_fallback() {
    for error in [
        "No connection: offline",
        "GitHub's rate limit was reached.",
        "invalid JSON",
    ] {
        let mut published = None;
        let result = releases_and_updates_with(
            || Err(error.into()),
            || panic!("no installed scan after failure"),
            || panic!("no fallback after failure"),
            |r| published = Some(r),
        );
        assert_eq!(published.unwrap().unwrap_err(), error);
        assert_eq!(result.unwrap_err(), error);
    }
}

/// GitHub stopped serving the game's repository: its releases API answers 404 for it. The list is
/// then Horizon's own mirror, which answers with the same JSON; a repository GitHub does serve is
/// read from GitHub alone.
#[test]
fn a_repository_github_refuses_is_read_from_horizon_s_mirror() {
    let asked = RefCell::new(Vec::new());
    let mirror = serde_json::json!([{
        "tag_name": "nightly", "name": "Nightly 2026-11-22 · f1bb66f", "prerelease": true
    }]);
    let list = release_list_with(|url| {
        asked.borrow_mut().push(url.to_owned());
        if url.starts_with("https://api.github.com/") {
            Err(format!("{url} answered 404"))
        } else {
            Ok(mirror.clone())
        }
    })
    .unwrap();
    assert_eq!(list, mirror);
    assert_eq!(
        *asked.borrow(),
        [
            format!("https://api.github.com/repos/{REPO}/releases?per_page=100"),
            format!("{}/releases.json", horizon_addresses::RELEASES_MIRROR),
        ]
    );
    // GitHub failing and the mirror failing both say so, in that order.
    let both = release_list_with(|url| Err(format!("{url} answered 404"))).unwrap_err();
    assert!(both.contains("api.github.com"), "{both}");
    assert!(both.contains(horizon_addresses::RELEASES_MIRROR), "{both}");
    // A list GitHub answers is used as it is: no second request.
    asked.borrow_mut().clear();
    release_list_with(|url| {
        asked.borrow_mut().push(url.to_owned());
        Ok(serde_json::json!([]))
    })
    .unwrap();
    assert_eq!(asked.borrow().len(), 1);
}

/// The signed checksums a release installs by come from Horizon's mirror when GitHub's fixed
/// address for them answers 404, at the same path under the mirror's root.
#[test]
fn a_release_file_github_refuses_comes_from_the_mirror() {
    let github = format!("https://github.com/{REPO}/releases/download/nightly/SHA256SUMS");
    let mirror = format!("{}/nightly/SHA256SUMS", horizon_addresses::RELEASES_MIRROR);
    let asked = RefCell::new(Vec::new());
    let download = |url: &str| -> Result<Option<Vec<u8>>, String> {
        asked.borrow_mut().push(url.to_owned());
        Ok((url == mirror).then(|| b"sums".to_vec()))
    };
    assert_eq!(
        fetch_release_file_with(&github, download).unwrap(),
        Some(b"sums".to_vec())
    );
    assert_eq!(*asked.borrow(), [github.clone(), mirror.clone()]);
    // A file GitHub does have is not fetched twice, and one of another repository (the launcher's
    // own releases, still on GitHub) is never sent to the mirror.
    asked.borrow_mut().clear();
    let launcher =
        "https://github.com/Tenuka22/horizon/releases/download/launcher@0.2.3/SHA256SUMS";
    assert_eq!(
        fetch_release_file_with(launcher, |url| {
            asked.borrow_mut().push(url.to_owned());
            Ok(Some(b"sums".to_vec()))
        })
        .unwrap(),
        Some(b"sums".to_vec())
    );
    assert_eq!(*asked.borrow(), [launcher.to_owned()]);
}

#[test]
fn publish_games_before_older_launcher_fallback() {
    let events = RefCell::new(Vec::new());
    let result = releases_and_updates_with(
        || Ok(serde_json::json!([{"tag_name": "v2026.10.14", "assets": []}])),
        Vec::new,
        || {
            launcher_releases_in_with(&serde_json::json!([]), |url| {
                assert_eq!(events.borrow().first(), Some(&"releases"));
                events.borrow_mut().push("fallback");
                if url.contains("matching-refs") {
                    Ok(serde_json::json!([{"ref": "refs/tags/launcher@99.0.0"}]))
                } else {
                    Ok(
                        serde_json::json!({"tag_name": "launcher@99.0.0", "assets": [{
                            "name": LAUNCHER_ASSET.unwrap_or("unsupported"),
                            "browser_download_url": "u", "size": 1
                        }]}),
                    )
                }
            })
        },
        |r| {
            assert_eq!(r.unwrap()[0].tag, "v2026.10.14");
            events.borrow_mut().push("releases");
        },
    )
    .unwrap();
    assert_eq!(*events.borrow(), ["releases", "fallback", "fallback"]);
    assert_eq!(result.launcher.is_some(), LAUNCHER_ASSET.is_some());
}

#[test]
fn failed_launcher_fallback_keeps_game_result_and_checks_stay_fresh() {
    let requests = AtomicUsize::new(0);
    for day in [14, 15] {
        let mut published = None;
        let updates = releases_and_updates_with(
            || {
                requests.fetch_add(1, Ordering::Relaxed);
                Ok(serde_json::json!([{"tag_name": format!("v2026.10.{day}")}]))
            },
            Vec::new,
            || launcher_releases_in_with(&serde_json::json!([]), |_| Err("offline".into())),
            |r| published = Some(r.unwrap()),
        )
        .unwrap();
        assert_eq!(published.unwrap()[0].tag, format!("v2026.10.{day}"));
        assert!(updates.launcher.is_none());
    }
    assert_eq!(requests.load(Ordering::Relaxed), 2);
}

#[test]
#[ignore = "local release-loading benchmark; run explicitly with --ignored --nocapture"]
fn benchmark_shared_startup_response() {
    let text = fixture();
    let launcher_list: serde_json::Value = serde_json::from_str(&text).unwrap();
    let requests = AtomicUsize::new(0);
    let load = |delay: Duration| {
        requests.fetch_add(1, Ordering::Relaxed);
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        serde_json::from_str(black_box(&text)).map_err(|e| e.to_string())
    };
    let old = || baseline(|| load(Duration::ZERO));
    let new = || shared(|| load(Duration::ZERO), &launcher_list);
    assert_eq!(
        serde_json::to_value(old()).unwrap(),
        serde_json::to_value(new()).unwrap()
    );
    let concurrent_old = || {
        std::thread::scope(|scope| {
            let releases = scope.spawn(|| {
                parse_releases(&load(Duration::from_millis(5)).unwrap(), ASSET, is_game_tag)
            });
            let updates = scope.spawn(|| {
                let list = load(Duration::from_millis(5)).unwrap();
                Updates {
                    horizon: horizon_update(
                        &parse_releases(&list, ASSET, is_game_tag),
                        &installed_fixture(),
                    ),
                    launcher: launcher_update(&parse_releases(
                        &list,
                        LAUNCHER_ASSET,
                        is_launcher_tag,
                    )),
                }
            });
            (releases.join().unwrap(), updates.join().unwrap())
        })
    };
    let threaded_new = || {
        std::thread::scope(|scope| {
            scope
                .spawn(|| shared(|| load(Duration::from_millis(5)), &launcher_list))
                .join()
                .unwrap()
        })
    };
    assert_eq!(
        serde_json::to_value(concurrent_old()).unwrap(),
        serde_json::to_value(threaded_new()).unwrap()
    );
    fn measure<T>(run: impl Fn() -> T, requests: &AtomicUsize) -> (u128, usize) {
        for _ in 0..20 {
            black_box(run());
        }
        requests.store(0, Ordering::Relaxed);
        let mut times: Vec<_> = (0..201)
            .map(|_| {
                let start = Instant::now();
                black_box(run());
                start.elapsed().as_nanos()
            })
            .collect();
        times.sort_unstable();
        (times[100], requests.load(Ordering::Relaxed))
    }
    println!(
        "fixture={} bytes; 100 releases; 20 warmups, 201 samples; median ns",
        text.len()
    );
    for (label, before, after) in [
        (
            "serial zero-delay work",
            measure(old, &requests),
            measure(new, &requests),
        ),
        (
            "concurrent startup, 5ms/request",
            measure(concurrent_old, &requests),
            measure(threaded_new, &requests),
        ),
    ] {
        assert_eq!((before.1, after.1), (402, 201));
        println!(
            "{label}: before={} after={} ratio={:.3}x requests={}->{}",
            before.0,
            after.0,
            before.0 as f64 / after.0 as f64,
            before.1,
            after.1
        );
    }
}
