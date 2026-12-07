use std::path::PathBuf;

use actix_web::body::MessageBody;
use actix_web::http::StatusCode;
use actix_web::web;
use ogg::PacketWriteEndInfo::{EndPage, EndStream, NormalPacket};

use super::*;

/// The recorder's page size: 25 packets.
const PAGE_PACKETS: usize = 25;

/// An Ogg/Opus recording of `packets` 20 ms packets, laid out as the recorder
/// writes one, and the file length after each page. With `finished`, it ends
/// with the recorder's empty end-of-stream packet.
fn recording(packets: usize, finished: bool) -> (Vec<u8>, Vec<usize>) {
    let mut writer = ogg::PacketWriter::new(Vec::new());
    let mut head = b"OpusHead\x01\x02\0\0".to_vec();
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    writer.write_packet(head, 1, EndPage, 0).unwrap();
    let tags = b"OpusTags\x06\0\0\0sakiot\0\0\0\0".to_vec();
    writer.write_packet(tags, 1, EndPage, 0).unwrap();
    let mut pages = vec![writer.inner().len()];
    for n in 1..=packets {
        // Distinct packets, so a test can tell segments apart.
        let packet = vec![u8::try_from(n % 251).unwrap(); 40 + n % 7];
        let end = if n % PAGE_PACKETS == 0 || n == packets {
            EndPage
        } else {
            NormalPacket
        };
        let granule = u64::try_from(n).unwrap() * 960;
        writer.write_packet(packet, 1, end, granule).unwrap();
        if matches!(end, EndPage) {
            pages.push(writer.inner().len());
        }
    }
    if finished {
        let granule = u64::try_from(packets).unwrap() * 960;
        writer
            .write_packet(Vec::new(), 1, EndStream, granule)
            .unwrap();
        pages.push(writer.inner().len());
    }
    (writer.into_inner(), pages)
}

/// A recording file in its own directory.
struct Source {
    _directory: tempfile::TempDir,
    path: PathBuf,
}

impl Source {
    fn new(bytes: &[u8]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("1700000000000-42.ogg");
        std::fs::write(&path, bytes).unwrap();
        Self {
            _directory: directory,
            path,
        }
    }

    /// Writes `bytes` in place of the file's contents, as if the recorder had
    /// written up to there.
    fn grow_to(&self, bytes: &[u8]) {
        std::fs::write(&self.path, bytes).unwrap();
    }
}

async fn body(response: HttpResponse) -> (StatusCode, String, Vec<u8>) {
    let status = response.status();
    let cache = response
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = response.into_body().try_into_bytes().unwrap().to_vec();
    (status, cache, bytes)
}

async fn playlist_text(indexes: &LiveIndexes, source: &Path, complete: bool) -> (String, String) {
    let (_, cache, bytes) = body(
        reply_playlist(indexes, source, complete, false)
            .await
            .unwrap(),
    )
    .await;
    (String::from_utf8(bytes).unwrap(), cache)
}

async fn segment(
    indexes: &LiveIndexes,
    source: &Path,
    name: &str,
    live: bool,
) -> Result<Vec<u8>, AppError> {
    let response = reply_media(indexes, source, media_name(name)?, async move { Ok(live) }).await?;
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        MEDIA_TYPE
    );
    let (_, cache, bytes) = body(response).await;
    assert_eq!(cache, MEDIA_CACHE);
    Ok(bytes)
}

#[actix_web::test]
async fn the_playlist_grows_with_the_recording() {
    let (bytes, pages) = recording(500, false);
    let indexes = LiveIndexes::default();
    // Headers only: the recorder has not written audio yet.
    let source = Source::new(&bytes[..pages[0]]);
    let (text, cache) = playlist_text(&indexes, &source.path, false).await;
    assert_eq!(cache, LIVE_PLAYLIST_CACHE);
    assert!(text.contains("#EXT-X-SERVER-CONTROL:CAN-SKIP-UNTIL=24\n"));
    assert!(!text.contains("#EXTINF"));
    assert!(!text.contains("#EXT-X-ENDLIST"));

    // 150 packets, then 250, the second update reading only the new pages.
    for (pages_written, listed) in [(6, 1), (10, 2)] {
        source.grow_to(&bytes[..pages[pages_written]]);
        let (text, cache) = playlist_text(&indexes, &source.path, false).await;
        assert_eq!(cache, LIVE_PLAYLIST_CACHE);
        assert_eq!(text.matches("#EXTINF:2.000000,").count(), listed);
        assert!(text.contains(&format!("seg_{}.m4s", listed - 1)));
        assert!(!text.contains(&format!("seg_{listed}.m4s")));
    }

    // A page the recorder is still writing is left for the next request.
    source.grow_to(&bytes[..pages[20] - 1]);
    let (text, _) = playlist_text(&indexes, &source.path, false).await;
    assert_eq!(text.matches("#EXTINF").count(), 4);
}

#[actix_web::test]
async fn the_playlist_ends_with_the_recording() {
    let indexes = LiveIndexes::default();
    // The recorder's end-of-stream page ends it, whatever the database says.
    let (finished, _) = recording(250, true);
    let source = Source::new(&finished);
    let (text, cache) = playlist_text(&indexes, &source.path, false).await;
    assert_eq!(cache, COMPLETE_PLAYLIST_CACHE);
    assert!(text.ends_with("#EXTINF:1.000000,\nseg_2.m4s\n#EXT-X-ENDLIST\n"));
    assert!(!text.contains("SERVER-CONTROL"));

    // A recorder that stopped without writing its last page: the database
    // says it is over.
    let (open, _) = recording(250, false);
    let source = Source::new(&open);
    let (live, _) = playlist_text(&indexes, &source.path, false).await;
    assert!(!live.contains("seg_2.m4s"));
    let (stopped, cache) = playlist_text(&indexes, &source.path, true).await;
    assert_eq!(cache, COMPLETE_PLAYLIST_CACHE);
    assert_eq!(stopped, text);
}

#[actix_web::test]
async fn segments_are_the_same_bytes_whenever_they_are_built() {
    let (bytes, pages) = recording(500, false);
    let source = Source::new(&bytes[..pages[10]]);
    let indexes = LiveIndexes::default();
    let init = segment(&indexes, &source.path, "init.mp4", true)
        .await
        .unwrap();
    let first = segment(&indexes, &source.path, "seg_1.m4s", true)
        .await
        .unwrap();

    // After the recording grows, and from an index built from scratch, as
    // after a restart.
    source.grow_to(&bytes);
    for indexes in [&indexes, &LiveIndexes::default()] {
        assert_eq!(
            segment(indexes, &source.path, "init.mp4", true)
                .await
                .unwrap(),
            init
        );
        assert_eq!(
            segment(indexes, &source.path, "seg_1.m4s", true)
                .await
                .unwrap(),
            first
        );
        // ffmpeg's zero-padded names, from a player that loaded its playlist
        // before the switch, are the same segment.
        assert_eq!(
            segment(indexes, &source.path, "seg_00001.m4s", true)
                .await
                .unwrap(),
            first
        );
    }
    assert_ne!(
        segment(&indexes, &source.path, "seg_2.m4s", true)
            .await
            .unwrap(),
        first
    );
}

#[actix_web::test]
async fn a_segment_the_playlist_does_not_list_is_not_found() {
    let (bytes, _) = recording(250, false);
    let source = Source::new(&bytes);
    let indexes = LiveIndexes::default();
    // A listed segment never asks whether the recording is live.
    let listed = reply_media(&indexes, &source.path, MediaName::Segment(1), async {
        Err(AppError::InternalError)
    })
    .await;
    assert!(listed.is_ok());

    // The shorter last segment, while the recording grows.
    assert!(matches!(
        segment(&indexes, &source.path, "seg_2.m4s", true).await,
        Err(AppError::FileNotFound)
    ));
    // Once its recorder has stopped, it is listed and served.
    let last = segment(&indexes, &source.path, "seg_2.m4s", false)
        .await
        .unwrap();
    assert!(!last.is_empty());
    // Past the end either way.
    for live in [true, false] {
        assert!(matches!(
            segment(&indexes, &source.path, "seg_3.m4s", live).await,
            Err(AppError::FileNotFound)
        ));
    }
}

#[actix_web::test]
async fn a_recording_that_is_not_opus_is_a_bad_request() {
    let mut writer = ogg::PacketWriter::new(Vec::new());
    writer
        .write_packet(b"\x01vorbis\0\0\0\0\x02".to_vec(), 1, EndPage, 0)
        .unwrap();
    let source = Source::new(&writer.into_inner());
    let indexes = LiveIndexes::default();
    assert!(matches!(
        reply_playlist(&indexes, &source.path, false, false).await,
        Err(AppError::BadRequest(_))
    ));
    assert!(matches!(
        segment(&indexes, &source.path, "init.mp4", false).await,
        Err(AppError::BadRequest(_))
    ));
}

#[actix_web::test]
async fn a_missing_file_is_not_found() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("gone.ogg");
    assert!(matches!(
        reply_playlist(&LiveIndexes::default(), &missing, false, false).await,
        Err(AppError::FileNotFound)
    ));
}

#[test]
fn media_names_are_init_and_numbered_segments_only() {
    assert_eq!(media_name("init.mp4").unwrap(), MediaName::Init);
    assert_eq!(media_name("seg_7.m4s").unwrap(), MediaName::Segment(7));
    for name in [
        "playlist.m3u8",
        "state",
        "../secret",
        "seg_.m4s",
        "seg_1.ts",
    ] {
        assert!(
            matches!(media_name(name), Err(AppError::BadRequest(_))),
            "{name}"
        );
    }
}

#[test]
fn only_hls_skip_yes_asks_for_a_delta_update() {
    let query = |text: &str| web::Query::<PlaylistQuery>::from_query(text).unwrap();
    assert!(query("_HLS_skip=YES").delta());
    assert!(query("_HLS_msn=12&_HLS_skip=YES").delta());
    assert!(!query("").delta());
    assert!(!query("_HLS_msn=12").delta());
    assert!(!query("_HLS_skip=NO").delta());
}

/// The playlist route is wrapped in `Compress`; the segment route is not.
/// Without a token the handlers answer 401, which is enough to see the
/// middleware at work.
#[actix_web::test]
async fn playlists_are_gzipped_and_segments_are_not() {
    use crate::audio::sessions::{session_live_playlist, session_live_segment};
    use actix_web::{App, test};

    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused")
        .unwrap();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool))
            .app_data(web::Data::new(LiveIndexes::default()))
            .service(
                web::scope("/api")
                    .service(session_live_playlist)
                    .service(session_live_segment),
            ),
    )
    .await;
    let encoding = |uri: &'static str| {
        let app = &app;
        async move {
            let request = test::TestRequest::get()
                .uri(uri)
                .insert_header((header::ACCEPT_ENCODING, "gzip"))
                .to_request();
            let response = test::call_service(app, request).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
            response
                .headers()
                .get(header::CONTENT_ENCODING)
                .map(|value| value.to_str().unwrap().to_owned())
        }
    };
    assert_eq!(
        encoding("/api/audio/sessions/1/live/2/playlist.m3u8").await,
        Some("gzip".to_owned())
    );
    assert_eq!(
        encoding("/api/audio/sessions/1/live/2/seg_0.m4s").await,
        None
    );
}
