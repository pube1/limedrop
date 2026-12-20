//! yt-dlp fallback for YouTube videos that refuse direct downloads.
//!
//! YouTube cuts non-browser clients off after the first minute unless they solve its JavaScript
//! challenges. yt-dlp does that with a JavaScript runtime, so Limedrop keeps its own copy of
//! yt-dlp (and, when Node.js isn't installed, Deno) under `<data dir>/tools` and only uses it
//! when the direct download is blocked. Both are fetched from their official GitHub releases and
//! checked against the published SHA-256 sums before they are ever run.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::error::DownloadError;

const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
const YTDLP_SUMS_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS";
const DENO_URL: &str =
    "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip";
const DENO_SUM_URL: &str =
    "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip.sha256sum";
/// YouTube changes often; a yt-dlp older than this is replaced before use (best effort).
const YTDLP_MAX_AGE: Duration = Duration::from_secs(3 * 24 * 3600);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `%LOCALAPPDATA%\tool53\tools` (or `$TOOL53_DATA_DIR/tools`).
pub fn default_tools_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("TOOL53_DATA_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join("tools");
    }
    if let Some(dir) = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join("tool53").join("tools");
    }
    std::env::temp_dir().join("tool53").join("tools")
}

/// Only YouTube pages go to yt-dlp: it is a fallback for YouTube, not a general extractor.
pub fn is_supported_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    host == "youtu.be"
        || host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtube-nocookie.com"
        || host.ends_with(".youtube-nocookie.com")
}

/// Live progress shared with the queue: bytes so far and the best known total.
#[derive(Debug, Default)]
pub struct YtDlpProgress {
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
}

#[derive(Debug, Clone)]
pub struct YtDlpJob {
    pub url: String,
    /// Output path without extension; yt-dlp appends `.mp4` (or `.webm`/`.mkv`).
    pub output_stem: PathBuf,
    /// Max height such as 1080, from the quality the user picked.
    pub max_height: Option<u32>,
    pub ffmpeg: Option<PathBuf>,
}

/// Format selector: best MP4/M4A over HTTPS (no HLS fragments), capped to `max_height`.
pub fn format_selector(max_height: Option<u32>, has_ffmpeg: bool) -> String {
    let cap = max_height.map(|h| format!("[height<={h}]")).unwrap_or_default();
    if !has_ffmpeg {
        // Without ffmpeg nothing can be merged: take the best single file.
        return format!("b{cap}[acodec!=none][vcodec!=none]/b");
    }
    format!(
        "bv*{cap}[ext=mp4][protocol=https]+ba[ext=m4a]/bv*{cap}[protocol=https]+ba/bv*{cap}+ba/b{cap}/b"
    )
}

/// Parses `480p`, `1080p60`, `hd1080`, `4K` and similar into a max height.
pub fn parse_max_height(quality: Option<&str>) -> Option<u32> {
    let q = quality?.trim().to_ascii_lowercase();
    match q.as_str() {
        "4k" | "2160p" | "hd2160" => return Some(2160),
        "8k" | "hd4320" => return Some(4320),
        _ => {}
    }
    let digits: String = q
        .trim_start_matches("hd")
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u32>().ok().filter(|h| (100..=4320).contains(h))
}

#[derive(Debug, PartialEq)]
enum Line {
    Total(u64),
    Progress { format: String, downloaded: u64, total: Option<u64> },
    Other,
}

fn parse_num(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() || s == "NA" || s == "None" {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0).map(|v| v as u64)
}

fn parse_line(line: &str) -> Line {
    if let Some(rest) = line.strip_prefix("LDT ") {
        let nums: Vec<u64> = rest.split(' ').take(3).map(|s| parse_num(s).unwrap_or(0)).collect();
        let pair = nums.first().copied().unwrap_or(0) + nums.get(1).copied().unwrap_or(0);
        let single = nums.get(2).copied().unwrap_or(0);
        return Line::Total(if pair > 0 { pair } else { single });
    }
    if let Some(rest) = line.strip_prefix("LDP ") {
        let f: Vec<&str> = rest.split('|').collect();
        if f.len() >= 4 {
            if let Some(downloaded) = parse_num(f[1]) {
                return Line::Progress {
                    format: f.get(4).copied().unwrap_or("").to_string(),
                    downloaded,
                    total: parse_num(f[2]).or_else(|| parse_num(f[3])),
                };
            }
        }
        return Line::Other;
    }
    Line::Other
}

fn hidden(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

fn tool_error(msg: impl Into<String>) -> DownloadError {
    DownloadError::ToolSetup(msg.into())
}

async fn fetch(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, DownloadError> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| tool_error(format!("could not download {url}: {e}")))?;
    if !resp.status().is_success() {
        return Err(tool_error(format!("could not download {url}: HTTP {}", resp.status())));
    }
    Ok(resp
        .bytes()
        .await
        .map_err(|e| tool_error(format!("could not download {url}: {e}")))?
        .to_vec())
}

fn find_sha256(sums: &str, file_name: Option<&str>) -> Option<String> {
    for line in sums.lines() {
        let line = line.trim();
        // `Hash : ABC...` (PowerShell Get-FileHash style, used by Deno)
        if let Some(rest) = line.strip_prefix("Hash") {
            let h = rest.trim_start_matches([' ', ':']).trim();
            if h.len() == 64 && file_name.is_none() {
                return Some(h.to_ascii_lowercase());
            }
            continue;
        }
        // `abc...  yt-dlp.exe`
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = name.trim_start_matches('*');
        if hash.len() == 64 && file_name.is_none_or(|f| f == name) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn verify(bytes: &[u8], expected: &str, what: &str) -> Result<(), DownloadError> {
    let actual = sha256_hex(bytes);
    if actual != expected {
        return Err(tool_error(format!("{what} checksum mismatch (expected {expected}, got {actual})")));
    }
    Ok(())
}

async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), DownloadError> {
    let tmp = path.with_extension("download");
    tokio::fs::write(&tmp, bytes).await?;
    let _ = tokio::fs::remove_file(path).await;
    tokio::fs::rename(&tmp, path).await?;
    Ok(())
}

fn is_stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_none_or(|age| age > YTDLP_MAX_AGE)
}

/// Returns a verified `yt-dlp.exe`, downloading or refreshing it as needed.
pub async fn ensure_ytdlp(client: &reqwest::Client, tools_dir: &Path) -> Result<PathBuf, DownloadError> {
    tokio::fs::create_dir_all(tools_dir).await?;
    let exe = tools_dir.join("yt-dlp.exe");
    let exists = exe.is_file();
    if exists && !is_stale(&exe) {
        return Ok(exe);
    }
    let result = async {
        let sums = String::from_utf8_lossy(&fetch(client, YTDLP_SUMS_URL).await?).into_owned();
        let expected = find_sha256(&sums, Some("yt-dlp.exe"))
            .ok_or_else(|| tool_error("yt-dlp checksum not published"))?;
        if exists && std::fs::read(&exe).map(|b| sha256_hex(&b) == expected).unwrap_or(false) {
            // Already the latest release: just mark it fresh.
            let _ = std::fs::File::options().append(true).open(&exe).and_then(|f| f.set_modified(SystemTime::now()));
            return Ok(());
        }
        let bytes = fetch(client, YTDLP_URL).await?;
        verify(&bytes, &expected, "yt-dlp")?;
        write_atomic(&exe, &bytes).await?;
        info!(path = %exe.display(), "yt-dlp installed");
        Ok::<(), DownloadError>(())
    }
    .await;
    match result {
        Ok(()) => Ok(exe),
        // An old copy still beats none: keep going with it if the refresh failed.
        Err(err) if exists => {
            warn!(error = %err, "could not refresh yt-dlp, using the existing copy");
            Ok(exe)
        }
        Err(err) => Err(err),
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// A JavaScript runtime for yt-dlp's YouTube challenge solver, as a `--js-runtimes` value.
/// Prefers an installed Node.js, then our own Deno, downloading Deno (~45 MB) if needed.
pub async fn ensure_js_runtime(client: &reqwest::Client, tools_dir: &Path) -> Result<String, DownloadError> {
    let deno = tools_dir.join("deno.exe");
    if deno.is_file() {
        return Ok(format!("deno:{}", deno.display()));
    }
    if let Some(node) = find_on_path("node.exe").or_else(|| find_on_path("node")) {
        return Ok(format!("node:{}", node.display()));
    }
    if let Some(found) = find_on_path("deno.exe") {
        return Ok(format!("deno:{}", found.display()));
    }

    tokio::fs::create_dir_all(tools_dir).await?;
    let sum_text = String::from_utf8_lossy(&fetch(client, DENO_SUM_URL).await?).into_owned();
    let expected = find_sha256(&sum_text, None).ok_or_else(|| tool_error("Deno checksum not published"))?;
    let zip = fetch(client, DENO_URL).await?;
    verify(&zip, &expected, "Deno")?;

    let unpack = tools_dir.join("deno-unpack");
    let _ = tokio::fs::remove_dir_all(&unpack).await;
    tokio::fs::create_dir_all(&unpack).await?;
    let zip_path = unpack.join("deno.zip");
    tokio::fs::write(&zip_path, &zip).await?;
    // Windows 10+ ships bsdtar, which reads zip files.
    let mut cmd = Command::new("tar");
    cmd.arg("-xf").arg(&zip_path).arg("-C").arg(&unpack).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    hidden(&mut cmd);
    let ok = cmd.status().await.map(|s| s.success()).unwrap_or(false);
    let extracted = unpack.join("deno.exe");
    if !ok || !extracted.is_file() {
        let _ = tokio::fs::remove_dir_all(&unpack).await;
        return Err(tool_error("could not unpack Deno"));
    }
    tokio::fs::rename(&extracted, &deno).await?;
    let _ = tokio::fs::remove_dir_all(&unpack).await;
    info!(path = %deno.display(), "Deno installed");
    Ok(format!("deno:{}", deno.display()))
}

fn build_args(job: &YtDlpJob, js_runtime: &str, path_file: &Path) -> Vec<String> {
    let mut args: Vec<String> = [
        "--no-config",
        "--no-playlist",
        "--newline",
        "--no-colors",
        "--progress",
        "--no-mtime",
        "--continue",
        "--retries",
        "10",
        "--fragment-retries",
        "10",
        "--progress-template",
        "download:LDP %(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(info.format_id)s",
        "--print",
        "before_dl:LDT %(requested_formats.0.filesize,requested_formats.0.filesize_approx|0)s %(requested_formats.1.filesize,requested_formats.1.filesize_approx|0)s %(filesize,filesize_approx|0)s",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // stdout uses the console code page on Windows, which mangles non-ASCII file names;
    // the final path goes to a UTF-8 file instead.
    args.push("--print-to-file".into());
    args.push("after_move:%(filepath)s".into());
    args.push(path_file.display().to_string());
    args.push("--js-runtimes".into());
    args.push(js_runtime.to_string());
    args.push("-f".into());
    args.push(format_selector(job.max_height, job.ffmpeg.is_some()));
    if let Some(ffmpeg) = &job.ffmpeg {
        args.push("--ffmpeg-location".into());
        args.push(ffmpeg.display().to_string());
        args.push("--merge-output-format".into());
        args.push("mp4/mkv".into());
    }
    args.push("-o".into());
    // `%` is yt-dlp's template character; titles were sanitized already but escape anyway.
    let stem = job.output_stem.display().to_string().replace('%', "%%");
    args.push(format!("{stem}.%(ext)s"));
    args.push("--".into());
    args.push(job.url.trim().to_string());
    args
}

/// Runs yt-dlp and returns the final file. Progress is published through `progress`.
pub async fn run_ytdlp(
    ytdlp: &Path,
    js_runtime: &str,
    job: &YtDlpJob,
    progress: Arc<YtDlpProgress>,
    cancel: CancellationToken,
) -> Result<PathBuf, DownloadError> {
    if !is_supported_url(&job.url) {
        return Err(DownloadError::InvalidUrl(job.url.clone()));
    }
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path_file = std::env::temp_dir().join(format!("limedrop-ytdlp-{}-{nanos}.txt", std::process::id()));
    // YouTube sometimes answers 403 for one of the URLs it handed out; a fresh run gets new
    // URLs and `--continue` picks the `.part` files up where they stopped.
    let mut attempt = 1;
    let result = loop {
        let res = run_ytdlp_inner(ytdlp, js_runtime, job, Arc::clone(&progress), cancel.clone(), &path_file).await;
        match &res {
            Err(DownloadError::YtDlpFailed { message, .. })
                if attempt < MAX_ATTEMPTS && is_retryable(message) && !cancel.is_cancelled() =>
            {
                warn!(attempt, message = %message, "yt-dlp failed, retrying");
                attempt += 1;
                tokio::select! {
                    _ = cancel.cancelled() => break Err(DownloadError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
            }
            _ => break res,
        }
    };
    let _ = tokio::fs::remove_file(&path_file).await;
    result
}

const MAX_ATTEMPTS: u32 = 4;

fn is_retryable(message: &str) -> bool {
    ["HTTP Error 403", "HTTP Error 5", "timed out", "Connection reset", "IncompleteRead"]
        .iter()
        .any(|needle| message.contains(needle))
}

async fn run_ytdlp_inner(
    ytdlp: &Path,
    js_runtime: &str,
    job: &YtDlpJob,
    progress: Arc<YtDlpProgress>,
    cancel: CancellationToken,
    path_file: &Path,
) -> Result<PathBuf, DownloadError> {
    let mut cmd = Command::new(ytdlp);
    cmd.args(build_args(job, js_runtime, path_file))
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hidden(&mut cmd);
    let mut child = cmd.spawn()?;

    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = (&mut stderr).take(64 * 1024).read_to_end(&mut buf).await;
        // Keep draining so yt-dlp never blocks on a full pipe.
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&buf).into_owned()
    });

    let reader = {
        let progress = Arc::clone(&progress);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut raw = Vec::new();
            let mut expected_total = 0u64;
            let mut per_format: HashMap<String, (u64, u64)> = HashMap::new();
            loop {
                raw.clear();
                match reader.read_until(b'\n', &mut raw).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let line = String::from_utf8_lossy(&raw);
                match parse_line(line.trim_end()) {
                    Line::Total(t) => expected_total = t,
                    Line::Progress { format, downloaded, total } => {
                        let entry = per_format.entry(format).or_insert((0, 0));
                        entry.0 = downloaded;
                        if let Some(t) = total {
                            entry.1 = t.max(downloaded);
                        }
                        let done: u64 = per_format.values().map(|v| v.0).sum();
                        let known: u64 = per_format.values().map(|v| v.1).sum();
                        progress.downloaded.store(done, Ordering::Relaxed);
                        progress.total.store(expected_total.max(known).max(done), Ordering::Relaxed);
                    }
                    Line::Other => {}
                }
            }
        })
    };

    let status = tokio::select! {
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            reader.abort();
            stderr_task.abort();
            return Err(DownloadError::Cancelled);
        }
        res = child.wait() => res?,
    };
    let _ = reader.await;
    let stderr_text = stderr_task.await.unwrap_or_default();

    if !status.success() {
        let message = stderr_text
            .lines()
            .rev()
            .find(|l| l.starts_with("ERROR:"))
            .unwrap_or_else(|| stderr_text.lines().last().unwrap_or("yt-dlp failed"))
            .trim()
            .to_string();
        return Err(DownloadError::YtDlpFailed { code: status.code(), message });
    }
    let path = tokio::fs::read_to_string(path_file)
        .await
        .ok()
        .and_then(|text| text.lines().map(str::trim).rfind(|l| !l.is_empty()).map(PathBuf::from));
    match path {
        Some(p) if p.is_file() => Ok(p),
        _ => Err(DownloadError::YtDlpFailed {
            code: status.code(),
            message: "yt-dlp finished without producing a file".into(),
        }),
    }
}

/// Leftovers of an unfinished yt-dlp run for `output_stem` (`<stem>.f299.mp4.part`, `.ytdl`, ...).
pub fn partial_files(output_stem: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(name)) = (output_stem.parent(), output_stem.file_name()) else {
        return Vec::new();
    };
    let prefix = format!("{}.", name.to_string_lossy());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let file = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            file.starts_with(&prefix)
                && (file.ends_with(".part") || file.ends_with(".ytdl") || file.contains(".part-Frag"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_youtube_pages() {
        assert!(is_supported_url("https://www.youtube.com/watch?v=3YlGBTswJ24"));
        assert!(is_supported_url("https://youtu.be/3YlGBTswJ24"));
        assert!(is_supported_url("https://m.youtube.com/shorts/abc"));
        assert!(!is_supported_url("https://evil-youtube.com/watch?v=x"));
        assert!(!is_supported_url("https://youtube.com.evil.test/"));
        assert!(!is_supported_url("file:///C:/Windows/win.ini"));
        assert!(!is_supported_url("--exec calc"));
    }

    #[test]
    fn parses_quality_labels() {
        assert_eq!(parse_max_height(Some("1080p60")), Some(1080));
        assert_eq!(parse_max_height(Some("hd720")), Some(720));
        assert_eq!(parse_max_height(Some("4K")), Some(2160));
        assert_eq!(parse_max_height(Some("best")), None);
        assert_eq!(parse_max_height(None), None);
    }

    #[test]
    fn parses_progress_output() {
        assert_eq!(parse_line("LDT 211563740 6175060 0"), Line::Total(217_738_800));
        assert_eq!(parse_line("LDT 0 0 5000"), Line::Total(5000));
        assert_eq!(
            parse_line("LDP downloading|9234558|NA|18525898.35|299"),
            Line::Progress { format: "299".into(), downloaded: 9_234_558, total: Some(18_525_898) }
        );
        assert_eq!(parse_line("[youtube] Extracting URL"), Line::Other);
    }

    #[test]
    fn finds_only_this_downloads_partial_files() {
        let dir = std::env::temp_dir().join(format!("limedrop-partials-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["clip.f299.mp4.part", "clip.f140.m4a.ytdl", "clip.mp4", "clip (1).f299.mp4.part", "clipper.mp4.part"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let mut found: Vec<String> = partial_files(&dir.join("clip"))
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        found.sort();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, vec!["clip.f140.m4a.ytdl", "clip.f299.mp4.part"]);
    }

    #[test]
    fn retries_only_transient_failures() {
        assert!(is_retryable("ERROR: unable to download video data: HTTP Error 403: Forbidden"));
        assert!(!is_retryable("ERROR: [youtube] x: Video unavailable"));
    }

    #[test]
    fn finds_published_checksums() {
        let ytdlp = "aaaa  yt-dlp\n4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6  yt-dlp.exe\n";
        assert_eq!(
            find_sha256(ytdlp, Some("yt-dlp.exe")).as_deref(),
            Some("4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6")
        );
        let deno = "\nAlgorithm : SHA256\nHash      : EFDEB5D780FABA02B4AF2DDDAAAE6B360C188F97F0E43774DF56E0240B7AEADE\nPath      : C:\\a\\deno.zip\n";
        assert_eq!(
            find_sha256(deno, None).as_deref(),
            Some("efdeb5d780faba02b4af2dddaaae6b360c188f97f0e43774df56e0240b7aeade")
        );
    }

    #[test]
    fn url_goes_after_the_option_terminator() {
        let job = YtDlpJob {
            url: "https://www.youtube.com/watch?v=x".into(),
            output_stem: PathBuf::from(r"C:\out\100% real"),
            max_height: Some(720),
            ffmpeg: None,
        };
        let args = build_args(&job, "node:C:\\node.exe", Path::new(r"C:\tmp\p.txt"));
        let n = args.len();
        assert_eq!(args[n - 2], "--");
        assert_eq!(args[n - 1], "https://www.youtube.com/watch?v=x");
        assert!(args.contains(&r"C:\out\100%% real.%(ext)s".to_string()));
    }
}
