use std::path::PathBuf;

use bb_format::{capture, marker, Frame, Info, Meta, Recording, Writer};
use bytes::Bytes;
use prost::Message;
use sc_telemetry_proto::v1::{FrameHeader, TelemetryStreamResponse};
use sc_telemetry_mock::sample_frames;

fn temp_path(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("bb-format-{}-{name}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

/// Sample frames with headers, 50 ms apart, and an unknown field 99 appended to each.
fn frames(count: usize) -> Vec<Frame> {
    sample_frames(count)
        .into_iter()
        .enumerate()
        .map(|(i, mut f)| {
            f.header = Some(FrameHeader {
                sequence: 100 + i as u64,
                game_time_unix_ms: 1_700_000_000_000 + i as i64 * 50,
            });
            let mut bytes = f.encode_to_vec();
            // Field 99, varint 1: a field from a newer schema.
            bytes.extend_from_slice(&[0x98, 0x06, 0x01]);
            Frame::new(i as u64 * 50_000, Bytes::from(bytes))
        })
        .collect()
}

#[test]
fn a_recording_round_trips_across_chunks_with_unknown_fields() {
    let path = temp_path("roundtrip.bbrec");
    let input = frames(300); // 15 s: several chunks
    let mut writer = Writer::create(&path, &Meta::new().with("source", "test")).expect("create");
    writer.add_marker(0, marker::CONNECTED, "").expect("marker");
    writer.add_actions(0, b"\x0a\x00").expect("actions");
    for f in &input {
        writer.push_frame(f.clone()).expect("push");
    }
    writer
        .add_marker(input.last().unwrap().t_us, marker::DISCONNECTED, "test end")
        .expect("marker");
    let summary = writer.finish().expect("finish");
    assert_eq!(summary.frames, 300);
    assert!(summary.stored_bytes < summary.raw_bytes, "zstd should shrink repetitive frames");

    let rec = Recording::open(&path).expect("open");
    assert_eq!(rec.frames, input, "frames must come back byte for byte");
    assert_eq!(rec.frames[10].sequence, 110);
    assert_eq!(rec.markers.len(), 2);
    assert_eq!(rec.actions.len(), 1);
    assert_eq!(rec.meta.get("source"), Some("test"));
    assert_eq!(rec.meta.get("finished"), Some("1"));
    assert_eq!(rec.index_at(1_000_000), 20);

    // The unknown field is still in the bytes, and the known fields still decode.
    let decoded = TelemetryStreamResponse::decode(rec.frames[0].bytes.as_ref()).expect("decodes");
    assert_eq!(decoded.header.unwrap().sequence, 100);
    assert!(rec.frames[0].bytes.ends_with(&[0x98, 0x06, 0x01]));

    let info = Info::read(&path).expect("info");
    assert_eq!(info.frames, 300);
    assert!(info.chunks >= 15);
    assert_eq!(info.seq_first, 100);
    assert_eq!(info.seq_last, 399);
    assert_eq!(info.markers.get(marker::CONNECTED), Some(&1));

    std::fs::remove_file(&path).ok();
}

#[test]
fn an_unfinished_recording_still_reads() {
    let path = temp_path("unfinished.bbrec");
    {
        let mut writer = Writer::create(&path, &Meta::new()).expect("create");
        for f in frames(30) {
            writer.push_frame(f).expect("push");
        }
        // Dropped without finish(), as after a crash of the app (not of the OS).
    }
    let rec = Recording::open(&path).expect("open");
    assert_eq!(rec.frames.len(), 30);
    assert_eq!(rec.meta.get("finished"), Some("0"));
    drop(rec);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[test]
fn create_refuses_an_existing_file() {
    let path = temp_path("exists.bbrec");
    std::fs::write(&path, b"x").unwrap();
    assert!(matches!(
        Writer::create(&path, &Meta::new()),
        Err(bb_format::FormatError::Exists(_))
    ));
    std::fs::remove_file(&path).ok();
}

#[test]
fn open_refuses_a_file_that_is_not_a_recording() {
    let path = temp_path("not.bbrec");
    rusqlite_free_empty_db(&path);
    assert!(Recording::open(&path).is_err());
    std::fs::remove_file(&path).ok();
}

fn rusqlite_free_empty_db(path: &PathBuf) {
    // An SQLite header with no application id is still "not a recording"; an arbitrary file too.
    std::fs::write(path, b"definitely not sqlite").unwrap();
}

#[test]
fn sdk_captures_round_trip_and_stay_compatible_with_the_mock() {
    let path = temp_path("capture.pb");
    let input = frames(5);
    assert_eq!(capture::export(&path, &input).expect("export"), 5);

    // The SDK reader decodes what we wrote.
    let sdk = sc_telemetry_mock::capture::read_file(&path).expect("SDK reads our export");
    assert_eq!(sdk.len(), 5);
    assert_eq!(sdk[2].header.as_ref().unwrap().sequence, 102);

    let back = capture::import(&path, 50_000).expect("import");
    let bytes: Vec<_> = back.iter().map(|f| f.bytes.clone()).collect();
    let expected: Vec<_> = input.iter().map(|f| f.bytes.clone()).collect();
    assert_eq!(bytes, expected);
    assert_eq!(back[4].t_us, 200_000);
    std::fs::remove_file(&path).ok();
}

#[test]
fn bookmarks_are_written_listed_edited_and_replaced_by_source() {
    use bb_format::{bookmarks, Bookmark};

    let path = temp_path("bookmarks.bbrec");
    let mut writer = Writer::create(&path, &Meta::new()).expect("create");
    for f in frames(40) {
        writer.push_frame(f).expect("frame");
    }
    writer
        .add_bookmark(&Bookmark::point(500_000, "hotkey mark", bookmarks::source::HOTKEY))
        .expect("bookmark");
    writer.finish().expect("finish");

    let added = bookmarks::add(&path, &Bookmark::range(1_500_000, 1_000_000, "fight", "manual")).unwrap();
    assert_eq!((added.t_start_us, added.t_end_us), (1_000_000, Some(1_500_000)), "ends in order");
    bookmarks::add(&path, &Bookmark::point(200_000, "old rule hit", bookmarks::source::rule("died"))).unwrap();
    bookmarks::add(&path, &Bookmark::point(300_000, "other rule", bookmarks::source::rule("other"))).unwrap();

    let all = bookmarks::list(&path).unwrap();
    assert_eq!(all.iter().map(|b| b.t_start_us).collect::<Vec<_>>(), [200_000, 300_000, 500_000, 1_000_000]);
    assert_eq!(Info::read(&path).unwrap().bookmarks, 4);

    let mut edited = added.clone();
    edited.label = "dogfight".into();
    edited.note = "two ships".into();
    edited.color = Some("#ff7b72".into());
    bookmarks::update(&path, &edited).unwrap();
    let rec = Recording::open(&path).unwrap();
    assert_eq!(rec.bookmarks.iter().find(|b| b.id == added.id), Some(&edited));

    // Running the rule "died" again replaces only its own bookmarks.
    let deleted = bookmarks::replace_sources(
        &path,
        &[bookmarks::source::rule("died")],
        &[Bookmark::point(800_000, "new rule hit", bookmarks::source::rule("died"))],
    )
    .unwrap();
    assert_eq!(deleted, 1);
    let labels: Vec<String> = bookmarks::list(&path).unwrap().into_iter().map(|b| b.label).collect();
    assert_eq!(labels, ["other rule", "hotkey mark", "new rule hit", "dogfight"]);

    assert!(bookmarks::delete(&path, added.id).unwrap());
    assert!(!bookmarks::delete(&path, added.id).unwrap());
    assert!(bookmarks::update(&path, &edited).is_err(), "it is gone");
    let _ = std::fs::remove_file(&path);
}
