//! AUD-08: the desktop's requests, written by `vinemix_ui::protocol`, go
//! through the engine's own handler, and the engine's replies come back
//! through the desktop's reader. Both ends take the protocol's names from
//! `vinemix-ipc`; this is the check that what one end writes the other reads.
//!
//! The engine is constructed on a disposable settings file and never started
//! (no mixer thread, no audio stream).

#![cfg(windows)]

use serde_json::json;
use vinemix_engine::control::respond;
use vinemix_engine::Engine;
use vinemix_ipc::{command, field, interest, snapshot};
use vinemix_ui::graph::reasons::is_revision_conflict;
use vinemix_ui::protocol::{parse_response_cached, request_with, Response, SnapshotCache};

/// Sends one desktop-built request line and reads the reply as the desktop
/// does. Also returns the raw reply and whether the engine would now stop.
fn exchange(engine: &Engine, line: &str, cache: &mut SnapshotCache) -> (Response, serde_json::Value, bool) {
    let (reply, stop) = respond(engine, line.as_bytes());
    let body = reply.strip_suffix('\n').expect("a reply ends its line");
    let response = parse_response_cached(body.as_bytes(), cache).expect("the desktop reads the engine's reply");
    (response, serde_json::from_str(body).unwrap(), stop)
}

#[test]
fn the_desktops_requests_and_the_engines_replies_round_trip() {
    let directory = std::env::temp_dir().join(format!("vinemix-ui-round-trip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    // Engine startup installs the application's file logger. Keep test
    // assertion messages visible in the Windows verification report.
    let test_hook = std::panic::take_hook();
    let engine = Engine::new(Some(directory.join("settings.json")));
    std::panic::set_hook(test_hook);
    let engine = engine.unwrap();
    let mut cache = SnapshotCache::default();

    let showing = json!({interest::SPECTRUM: [], interest::APPLICATIONS: false});
    let line = request_with("first", command::SNAPSHOT, None, None, cache.known(), Some(&showing), true);
    let (first, raw, stop) = exchange(&engine, &line, &mut cache);
    assert!(first.ok && !stop, "{}", first.error);
    assert_eq!(first.protocol_version, vinemix_ipc::VERSION);
    assert_eq!(first.request_id, "first");
    let held = first.snapshot.expect("a snapshot reply carries the snapshot");
    assert_eq!(held.engine_protocol_version, vinemix_ipc::VERSION);
    assert_eq!(held.engine_pid, std::process::id());
    assert_eq!(held.engine_version, vinemix_platform::release::VERSION);
    assert!(held.is_settings_usable(), "settings state {:?}", held.settings_state);
    assert!(held.backup_path.ends_with(".bak") && !held.settings_path.is_empty() && !held.log_path.is_empty());
    assert!(raw[field::SNAPSHOT].get(snapshot::CONFIGURATION).is_some(), "nothing was held, so everything is sent");

    // The tokens the desktop names are the ones the engine recognises: the
    // unchanged configuration is left out and read back from the cache.
    let line = request_with("second", command::SNAPSHOT, None, None, cache.known(), None, true);
    let (second, raw, _) = exchange(&engine, &line, &mut cache);
    assert!(second.ok, "{}", second.error);
    assert!(raw[field::SNAPSHOT].get(snapshot::CONFIGURATION).is_none(), "the engine did not recognise the desktop's token");
    assert_eq!(second.snapshot.unwrap().configuration, held.configuration);

    let mut edited = held.configuration.clone();
    edited.graph.nodes[0].gain_db = -6.0;
    let revision = held.configuration.revision;
    let line = request_with("third", command::CONFIGURE, Some(&edited), Some(revision), cache.known(), None, true);
    let (configured, _, _) = exchange(&engine, &line, &mut cache);
    assert!(configured.ok, "{}", configured.error);
    let applied = configured.snapshot.unwrap().configuration;
    assert_eq!(applied.revision, revision + 1);
    assert_eq!(applied.graph.nodes[0].gain_db, -6.0);

    // The same edit against the revision it has already replaced.
    let line = request_with("fourth", command::CONFIGURE, Some(&edited), Some(revision), cache.known(), None, true);
    let (stale, _, stop) = exchange(&engine, &line, &mut cache);
    assert!(!stale.ok && !stop);
    assert_eq!(stale.request_id, "fourth");
    assert!(is_revision_conflict(&stale.error_code, ""), "the desktop does not know the engine's code {:?}", stale.error_code);

    let line = request_with("fifth", command::SHUTDOWN, None, None, None, None, true);
    let (stopped, _, stop) = exchange(&engine, &line, &mut cache);
    assert!(stopped.ok && stop, "{}", stopped.error);
    assert_eq!(stopped.save_error, "");

    drop(engine);
    let _ = std::fs::remove_dir_all(directory);
}
