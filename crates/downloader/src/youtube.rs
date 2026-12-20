//! Pure-Rust YouTube Innertube player resolver (zero `yt-dlp` dependency).
//!
//! Chrome's web player uses SABR/UMP streaming (`sabr.malformed_config` on plain GET).
//! This module queries YouTube's public `youtubei/v1/player` endpoint with non-SABR
//! client profiles to obtain direct HTTP-downloadable MP4/M4A stream URLs.
//! DRM-protected and cipher-only streams are skipped.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolvedStream {
    pub url: String,
    pub mime: String,
    pub kind: String,
    pub quality: Option<String>,
    pub content_length: Option<u64>,
    pub itag: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct YouTubeResolved {
    pub video_id: String,
    pub title: String,
    pub headers: BTreeMap<String, String>,
    pub video: ResolvedStream,
    pub audio: Option<ResolvedStream>,
}

#[derive(Debug, thiserror::Error)]
pub enum YouTubeResolveError {
    #[error("Invalid YouTube video ID or URL: {0}")]
    InvalidUrl(String),
    #[error("HTTP error contacting YouTube player API: {0}")]
    Http(#[from] reqwest::Error),
    #[error("YouTube did not return any direct downloadable (non-SABR/non-DRM) streams: {0}")]
    NoDirectStreams(String),
    /// YouTube answered, but only lets the first part of the file be read (it wants a
    /// proof-of-origin token) or asks to sign in to prove we're not a bot.
    #[error("YouTube blocked this download: {reason}")]
    Blocked { reason: String, video_id: String, title: Option<String> },
}

/// Byte offsets checked before a URL is trusted: start, middle and end of the file.
/// YouTube now serves only roughly the first minute of a stream to clients without a
/// proof-of-origin token and answers 403 further in, so checking the start alone
/// would queue a download that can never finish.
pub fn verification_offsets(content_length: Option<u64>) -> Vec<u64> {
    match content_length {
        Some(len) if len > 4096 => vec![0, len / 2, len - 1024],
        _ => vec![0],
    }
}

async fn fully_readable(
    client: &reqwest::Client,
    stream: &ResolvedStream,
    user_agent: &str,
) -> bool {
    for offset in verification_offsets(stream.content_length) {
        let ok = match client
            .get(&stream.url)
            .header("User-Agent", user_agent)
            .header("Range", format!("bytes={offset}-{}", offset + 1023))
            .send()
            .await
        {
            Ok(r) => r.status().as_u16() == 206 || r.status().is_success(),
            Err(_) => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

struct ClientProfile {
    name: &'static str,
    client_name: &'static str,
    client_version: &'static str,
    user_agent: &'static str,
    extra_context: fn() -> Value,
}

fn android_vr_extra() -> Value {
    json!({
        "androidSdkVersion": 32,
        "osName": "Android",
        "osVersion": "12L",
        "deviceMake": "Oculus",
        "deviceModel": "Quest 3"
    })
}

fn ios_extra() -> Value {
    json!({
        "osName": "iPhone",
        "osVersion": "18.1.0.22B83",
        "deviceMake": "Apple",
        "deviceModel": "iPhone16,2"
    })
}

fn android_extra() -> Value {
    json!({
        "androidSdkVersion": 34,
        "osName": "Android",
        "osVersion": "14"
    })
}

const CLIENT_PROFILES: &[ClientProfile] = &[
    ClientProfile {
        name: "ANDROID_VR",
        client_name: "ANDROID_VR",
        client_version: "1.61.48",
        user_agent: "com.google.android.apps.youtube.vr.oculus/1.61.48 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
        extra_context: android_vr_extra,
    },
    ClientProfile {
        name: "IOS",
        client_name: "IOS",
        client_version: "20.10.4",
        user_agent: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_1_0 like Mac OS X;)",
        extra_context: ios_extra,
    },
    ClientProfile {
        name: "ANDROID",
        client_name: "ANDROID",
        client_version: "20.10.38",
        user_agent: "com.google.android.youtube/20.10.38 (Linux; U; Android 14) gzip",
        extra_context: android_extra,
    },
];

/// Extracts an 11-character YouTube video ID from a URL or bare ID string.
pub fn extract_youtube_video_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if is_valid_video_id(trimmed) {
        return Some(trimmed.to_string());
    }

    let parsed = reqwest::Url::parse(trimmed).ok()?;
    let host = parsed.host_str()?.to_lowercase();

    if host == "youtu.be" {
        let seg = parsed.path_segments()?.next()?;
        if is_valid_video_id(seg) {
            return Some(seg.to_string());
        }
        return None;
    }

    if host.ends_with("youtube.com") {
        if let Some((_, v)) = parsed.query_pairs().find(|(k, _)| k == "v") {
            if is_valid_video_id(&v) {
                return Some(v.to_string());
            }
        }
        let segments: Vec<&str> = parsed.path_segments()?.collect();
        for pair in segments.windows(2) {
            if matches!(pair[0], "shorts" | "embed" | "live" | "v") && is_valid_video_id(pair[1]) {
                return Some(pair[1].to_string());
            }
        }
    }

    None
}

fn is_valid_video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn strip_mime(raw: &str) -> String {
    raw.split(';').next().unwrap_or("").trim().to_lowercase()
}

fn is_sabr_url(url: &str) -> bool {
    url.contains("sabr=1") || url.contains("ump=1")
}

fn parse_stream(fmt: &Value, default_kind: &str) -> Option<ResolvedStream> {
    // Skip DRM or signatureCipher-only entries without a direct URL
    if fmt.get("drmFamilies").is_some() {
        return None;
    }
    let url = fmt.get("url")?.as_str()?.trim();
    if url.is_empty() || is_sabr_url(url) {
        return None;
    }

    let raw_mime = fmt.get("mimeType").and_then(Value::as_str).unwrap_or("");
    let mime = strip_mime(raw_mime);
    let kind = if mime.starts_with("audio/") {
        "audio"
    } else if mime.starts_with("video/") {
        "video"
    } else {
        default_kind
    };

    let content_length = fmt
        .get("contentLength")
        .and_then(|v| match v {
            Value::String(s) => s.parse::<u64>().ok(),
            Value::Number(n) => n.as_u64(),
            _ => None,
        })
        .filter(|&n| n > 0);

    let quality = fmt
        .get("qualityLabel")
        .and_then(Value::as_str)
        .or_else(|| fmt.get("quality").and_then(Value::as_str))
        .map(str::to_string);

    let itag = fmt.get("itag").and_then(Value::as_i64);

    Some(ResolvedStream {
        url: url.to_string(),
        mime,
        kind: kind.to_string(),
        quality,
        content_length,
        itag,
    })
}

fn video_rank(fmt: &Value) -> (u8, u64, u64) {
    let raw_mime = fmt.get("mimeType").and_then(Value::as_str).unwrap_or("");
    let mime = strip_mime(raw_mime);
    // Prefer MP4/H.264 (broadest Windows/VLC compatibility) over WebM
    let container_score = if mime == "video/mp4" {
        if raw_mime.contains("avc1") {
            3
        } else {
            2
        }
    } else {
        1
    };
    let height = fmt.get("height").and_then(Value::as_u64).unwrap_or(0);
    // Cap preference at 1080p so files stay practical, falling back to higher if needed
    let preferred_height = if height <= 1080 { height } else { 1080 };
    let bitrate = fmt.get("bitrate").and_then(Value::as_u64).unwrap_or(0);
    (container_score, preferred_height, bitrate)
}

fn audio_rank(fmt: &Value) -> (u8, u64) {
    let raw_mime = fmt.get("mimeType").and_then(Value::as_str).unwrap_or("");
    let mime = strip_mime(raw_mime);
    let container_score = if mime == "audio/mp4" { 2 } else { 1 };
    let bitrate = fmt.get("bitrate").and_then(Value::as_u64).unwrap_or(0);
    (container_score, bitrate)
}

fn pick_best_from_response(
    video_id: &str,
    data: &Value,
    user_agent: &str,
) -> Option<YouTubeResolved> {
    let title = data
        .pointer("/videoDetails/title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(video_id)
        .to_string();

    let mut headers = BTreeMap::new();
    headers.insert("User-Agent".to_string(), user_agent.to_string());

    let adaptive = data
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array);
    let progressive = data
        .pointer("/streamingData/formats")
        .and_then(Value::as_array);

    // 1. Prefer best adaptive video + audio pair (up to 1080p, MP4/M4A preferred)
    if let Some(list) = adaptive {
        let mut videos: Vec<(&Value, ResolvedStream)> = list
            .iter()
            .filter_map(|f| {
                let s = parse_stream(f, "video")?;
                (s.kind == "video").then_some((f, s))
            })
            .collect();
        let mut audios: Vec<(&Value, ResolvedStream)> = list
            .iter()
            .filter_map(|f| {
                let s = parse_stream(f, "audio")?;
                (s.kind == "audio").then_some((f, s))
            })
            .collect();

        videos.sort_by_key(|(f, _)| std::cmp::Reverse(video_rank(f)));
        audios.sort_by_key(|(f, _)| std::cmp::Reverse(audio_rank(f)));

        if let (Some((_, best_v)), Some((_, best_a))) = (videos.first(), audios.first()) {
            return Some(YouTubeResolved {
                video_id: video_id.to_string(),
                title,
                headers,
                video: best_v.clone(),
                audio: Some(best_a.clone()),
            });
        }
    }

    // 2. Fallback to progressive muxed format (contains both video + audio in one file)
    if let Some(list) = progressive {
        let mut muxed: Vec<(&Value, ResolvedStream)> = list
            .iter()
            .filter_map(|f| {
                let s = parse_stream(f, "video")?;
                (s.kind == "video").then_some((f, s))
            })
            .collect();
        muxed.sort_by_key(|(f, _)| std::cmp::Reverse(video_rank(f)));
        if let Some((_, best_v)) = muxed.first() {
            return Some(YouTubeResolved {
                video_id: video_id.to_string(),
                title,
                headers,
                video: best_v.clone(),
                audio: None,
            });
        }
    }

    None
}

/// Resolves a YouTube URL or 11-character video ID into direct downloadable MP4/M4A URLs.
pub async fn resolve_youtube_video(
    client: &reqwest::Client,
    input: &str,
) -> Result<YouTubeResolved, YouTubeResolveError> {
    let video_id = extract_youtube_video_id(input)
        .ok_or_else(|| YouTubeResolveError::InvalidUrl(input.to_string()))?;

    let mut reasons = Vec::new();
    let mut blocked = false;
    let mut title: Option<String> = None;

    for profile in CLIENT_PROFILES {
        let mut client_ctx = json!({
            "clientName": profile.client_name,
            "clientVersion": profile.client_version,
            "hl": "en",
            "gl": "US"
        });
        if let (Some(base), Value::Object(extra)) =
            (client_ctx.as_object_mut(), (profile.extra_context)())
        {
            for (k, v) in extra {
                base.insert(k, v);
            }
        }

        let body = json!({
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true,
            "context": {
                "client": client_ctx
            }
        });

        let resp = match client
            .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
            .header("User-Agent", profile.user_agent)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                reasons.push(format!("{}: {e}", profile.name));
                continue;
            }
        };

        if !resp.status().is_success() {
            reasons.push(format!("{}: HTTP {}", profile.name, resp.status()));
            continue;
        }

        let data: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                reasons.push(format!("{}: invalid json ({e})", profile.name));
                continue;
            }
        };

        if title.is_none() {
            title = data
                .pointer("/videoDetails/title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }

        if let Some(resolved) = pick_best_from_response(&video_id, &data, profile.user_agent) {
            let video_ok = fully_readable(client, &resolved.video, profile.user_agent).await;
            let audio_ok = match &resolved.audio {
                Some(audio) => fully_readable(client, audio, profile.user_agent).await,
                None => true,
            };
            if video_ok && audio_ok {
                return Ok(resolved);
            }
            blocked = true;
            reasons.push(format!("{}: stream cut off after the first part (403)", profile.name));
            continue;
        }

        let status = data
            .pointer("/playabilityStatus/status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let reason = data
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .unwrap_or("no direct formats");
        if matches!(status, "LOGIN_REQUIRED" | "UNPLAYABLE") && reason.contains("bot") {
            blocked = true;
        }
        reasons.push(format!("{}: {status} ({reason})", profile.name));
    }

    if blocked {
        Err(YouTubeResolveError::Blocked {
            reason: reasons.join("; "),
            video_id,
            title,
        })
    } else {
        Err(YouTubeResolveError::NoDirectStreams(reasons.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_start_middle_and_end_of_a_stream() {
        assert_eq!(verification_offsets(Some(211_567_976)), vec![0, 105_783_988, 211_566_952]);
        assert_eq!(verification_offsets(Some(100)), vec![0]);
        assert_eq!(verification_offsets(None), vec![0]);
    }

    #[test]
    fn extracts_video_id_from_all_url_forms() {
        assert_eq!(
            extract_youtube_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=12s"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            extract_youtube_video_id("https://youtu.be/dQw4w9WgXcQ?si=abc"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            extract_youtube_video_id("https://www.youtube.com/shorts/dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            extract_youtube_video_id("dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(extract_youtube_video_id("https://example.com/foo"), None);
    }

    #[test]
    fn picks_best_non_sabr_adaptive_pair_and_skips_drm() {
        let mock = json!({
            "videoDetails": { "title": "Test Video" },
            "streamingData": {
                "adaptiveFormats": [
                    {
                        "itag": 137,
                        "url": "https://rr1.googlevideo.com/videoplayback?id=1&sabr=1",
                        "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                        "height": 1080,
                        "bitrate": 5000000
                    },
                    {
                        "itag": 136,
                        "url": "https://rr1.googlevideo.com/videoplayback?id=1&itag=136",
                        "mimeType": "video/mp4; codecs=\"avc1.4d401f\"",
                        "height": 720,
                        "bitrate": 2500000,
                        "contentLength": "123456"
                    },
                    {
                        "itag": 140,
                        "url": "https://rr1.googlevideo.com/videoplayback?id=1&itag=140",
                        "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                        "bitrate": 128000,
                        "contentLength": "45678"
                    },
                    {
                        "itag": 999,
                        "url": "https://rr1.googlevideo.com/videoplayback?id=1&drm=1",
                        "mimeType": "video/mp4",
                        "drmFamilies": ["WIDEVINE"],
                        "height": 1080,
                        "bitrate": 9000000
                    }
                ]
            }
        });
        let res = pick_best_from_response("dQw4w9WgXcQ", &mock, "TestUA").unwrap();
        assert_eq!(res.title, "Test Video");
        assert_eq!(res.video.itag, Some(136));
        assert_eq!(res.audio.as_ref().unwrap().itag, Some(140));
    }
}
