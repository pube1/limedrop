use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use downloader::{
    discover_ffmpeg, download_hls_or_dash, format_ffmpeg_headers, mux_video_audio, DownloadError,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn make_temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tool53_ffmpeg_test_{name}_{}_{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn verify_media_valid(ffmpeg: &Path, media: &Path) {
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(media)
        .args(["-f", "null", "-"])
        .output()
        .expect("run ffmpeg verify");
    assert!(
        out.status.success(),
        "ffmpeg validation failed for {}: {}",
        media.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn format_ffmpeg_headers_emits_crlf_on_every_and_last_line() {
    let mut headers = BTreeMap::new();
    headers.insert("Referer\r\n".to_string(), "https://example.com/\n".to_string());
    headers.insert("Cookie".to_string(), "a=1; b=2\r\nX-Injected: bad".to_string());
    headers.insert("User-Agent".to_string(), "Tool53/1.0".to_string());

    let formatted = format_ffmpeg_headers(&headers);
    assert_eq!(
        formatted,
        "Cookie: a=1; b=2X-Injected: bad\r\nReferer: https://example.com/\r\nUser-Agent: Tool53/1.0\r\n"
    );
    assert!(formatted.ends_with("\r\n"));
    let lines: Vec<&str> = formatted.split_inclusive("\r\n").collect();
    assert_eq!(lines.len(), 3);
    for line in lines {
        assert!(line.ends_with("\r\n"));
    }

    assert_eq!(format_ffmpeg_headers(&BTreeMap::new()), "");
}

#[test]
fn discover_ffmpeg_finds_local_binary() {
    let ffmpeg = discover_ffmpeg(None).expect("ffmpeg should be discovered on this machine");
    assert!(ffmpeg.is_file(), "discovered path must exist: {ffmpeg:?}");
}

#[tokio::test]
async fn real_ffmpeg_hls_download_and_video_audio_mux_c_copy() {
    let ffmpeg = discover_ffmpeg(None).expect("ffmpeg installed");
    let dir = make_temp_dir("real_ffmpeg");

    // 1. Generate synthetic video-only and audio-only MP4 files
    let video_path = dir.join("video_track.mp4");
    let audio_path = dir.join("audio_track.mp4");

    let status_v = Command::new(&ffmpeg)
        .args([
            "-y",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=160x120:r=10:d=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&video_path)
        .output()
        .expect("generate synthetic video");
    assert!(
        status_v.status.success(),
        "failed generating video: {}",
        String::from_utf8_lossy(&status_v.stderr)
    );

    let status_a = Command::new(&ffmpeg)
        .args([
            "-y",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-c:a",
            "aac",
        ])
        .arg(&audio_path)
        .output()
        .expect("generate synthetic audio");
    assert!(
        status_a.status.success(),
        "failed generating audio: {}",
        String::from_utf8_lossy(&status_a.stderr)
    );

    // 2. Test mux_video_audio (-c copy) and verify intermediate tracks are deleted
    let muxed_out = dir.join("merged_out.mp4");
    let muxed_size = mux_video_audio(
        &ffmpeg,
        &video_path,
        &audio_path,
        &muxed_out,
        CancellationToken::new(),
    )
    .await
    .expect("mux_video_audio succeeds");

    assert!(muxed_size > 0);
    assert!(muxed_out.is_file());
    assert!(!video_path.exists(), "intermediate video track must be deleted");
    assert!(!audio_path.exists(), "intermediate audio track must be deleted");
    verify_media_valid(&ffmpeg, &muxed_out);

    // 3. Generate a local HLS playlist + .ts segment(s) from muxed_out
    let hls_dir = dir.join("hls");
    std::fs::create_dir_all(&hls_dir).unwrap();
    let playlist_path = hls_dir.join("stream.m3u8");
    let seg_pattern = hls_dir.join("seg_%03d.ts");

    let status_hls = Command::new(&ffmpeg)
        .args(["-y", "-nostdin", "-i"])
        .arg(&muxed_out)
        .args(["-c", "copy", "-f", "hls", "-hls_time", "1", "-hls_segment_filename"])
        .arg(&seg_pattern)
        .arg(&playlist_path)
        .output()
        .expect("generate synthetic HLS");
    assert!(
        status_hls.status.success(),
        "failed generating HLS: {}",
        String::from_utf8_lossy(&status_hls.stderr)
    );

    // Serve HLS directory over local axum server and assert custom headers arrive
    let seen_cookies = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_cookies_state = Arc::clone(&seen_cookies);
    let hls_dir_state = hls_dir.clone();

    let app = Router::new()
        .route(
            "/hls/{file}",
            get(
                move |AxumPath(file): AxumPath<String>,
                      State((dir_path, cookies)): State<(PathBuf, Arc<Mutex<Vec<String>>>)>,
                      headers: HeaderMap| async move {
                    if let Some(c) = headers.get("cookie").and_then(|v| v.to_str().ok()) {
                        cookies.lock().unwrap().push(c.to_string());
                    }
                    let target = dir_path.join(&file);
                    match tokio::fs::read(&target).await {
                        Ok(bytes) => (StatusCode::OK, bytes).into_response(),
                        Err(_) => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .with_state((hls_dir_state, seen_cookies_state));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let mut req_headers = BTreeMap::new();
    req_headers.insert("Cookie".to_string(), "hls_sess=ok".to_string());
    req_headers.insert("Referer".to_string(), "https://example.com/hls".to_string());

    let hls_out = dir.join("hls_downloaded.mp4");
    let hls_size = download_hls_or_dash(
        &ffmpeg,
        &format!("http://{addr}/hls/stream.m3u8"),
        &req_headers,
        &hls_out,
        CancellationToken::new(),
    )
    .await
    .expect("download_hls_or_dash succeeds");

    assert!(hls_size > 0);
    assert!(hls_out.is_file());
    verify_media_valid(&ffmpeg, &hls_out);
    assert!(
        seen_cookies
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "hls_sess=ok"),
        "ffmpeg must forward CRLF-formatted -headers to HLS server"
    );

    // 4. Verify pre-cancelled mux_video_audio preserves input files
    let v_keep = dir.join("keep_v.mp4");
    let a_keep = dir.join("keep_a.mp4");
    std::fs::copy(&hls_out, &v_keep).unwrap();
    std::fs::copy(&hls_out, &a_keep).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = mux_video_audio(&ffmpeg, &v_keep, &a_keep, &dir.join("nope.mp4"), cancel)
        .await
        .expect_err("cancelled mux must return Cancelled");
    assert!(matches!(err, DownloadError::Cancelled));
    assert!(v_keep.exists() && a_keep.exists());

    let _ = std::fs::remove_dir_all(&dir);
}
