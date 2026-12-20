use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::error::DownloadError;

const MAX_STDERR_BYTES: usize = 64 * 1024;

/// Discovers the `ffmpeg` executable in priority order:
/// 1. `configured` (`config.ffmpeg_path`)
/// 2. `FFMPEG_PATH` environment variable
/// 3. `ffmpeg` on `PATH`
/// 4. Windows fallback: `%LOCALAPPDATA%\Microsoft\WinGet\Links\ffmpeg.exe`
pub fn discover_ffmpeg(configured: Option<&Path>) -> Result<PathBuf, DownloadError> {
    let env_ffmpeg = std::env::var_os("FFMPEG_PATH").map(PathBuf::from);
    let path_env = std::env::var_os("PATH");
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    discover_ffmpeg_with_sources(
        configured,
        env_ffmpeg.as_deref(),
        path_env.as_deref(),
        local_app_data.as_deref(),
    )
}

pub(crate) fn discover_ffmpeg_with_sources(
    configured: Option<&Path>,
    env_ffmpeg: Option<&Path>,
    path_env: Option<&OsStr>,
    local_app_data: Option<&Path>,
) -> Result<PathBuf, DownloadError> {
    if let Some(p) = configured {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        if p.components().count() == 1 {
            if let Some(found) = find_in_path(p.as_os_str(), path_env) {
                return Ok(found);
            }
        }
    }

    if let Some(p) = env_ffmpeg.filter(|p| !p.as_os_str().is_empty()) {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
    }

    let bin_name = if cfg!(windows) {
        OsStr::new("ffmpeg.exe")
    } else {
        OsStr::new("ffmpeg")
    };
    if let Some(found) = find_in_path(bin_name, path_env) {
        return Ok(found);
    }

    #[cfg(windows)]
    if let Some(base) = local_app_data {
        let winget_link = base
            .join("Microsoft")
            .join("WinGet")
            .join("Links")
            .join("ffmpeg.exe");
        if winget_link.is_file() {
            return Ok(winget_link);
        }
    }

    #[cfg(not(windows))]
    let _ = local_app_data;

    Err(DownloadError::FfmpegNotFound)
}

fn find_in_path(bin_name: &OsStr, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let path_env = path_env?;
    for dir in std::env::split_paths(path_env) {
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            let with_exe = candidate.with_extension("exe");
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

/// Formats HTTP headers for `ffmpeg -headers`:
/// strips `\r` and `\n` from keys/values and emits `Key: Value\r\n` on every line,
/// including a trailing `\r\n` on the final line.
pub fn format_ffmpeg_headers(headers: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    for (k, v) in headers {
        let clean_k = k.replace(['\r', '\n'], "");
        let clean_k = clean_k.trim();
        if clean_k.is_empty() {
            continue;
        }
        let clean_v = v.replace(['\r', '\n'], "");
        out.push_str(clean_k);
        out.push_str(": ");
        out.push_str(&clean_v);
        out.push_str("\r\n");
    }
    out
}

fn temp_output_path(output_path: &Path, suffix: &str) -> PathBuf {
    let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = output_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("output");
    parent.join(format!("{stem}.{suffix}.mp4"))
}

fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

async fn read_bounded_stderr(mut stderr: tokio::process::ChildStderr) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > MAX_STDERR_BYTES {
                    let excess = buf.len() - MAX_STDERR_BYTES;
                    buf.drain(..excess);
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn run_ffmpeg_with_cancel(
    mut cmd: Command,
    temp_path: &Path,
    cancel_token: &CancellationToken,
) -> Result<(), DownloadError> {
    if cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let stderr_handle = child.stderr.take().map(|s| tokio::spawn(read_bounded_stderr(s)));

    let wait_res = tokio::select! {
        _ = cancel_token.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(h) = stderr_handle {
                h.abort();
            }
            let _ = tokio::fs::remove_file(temp_path).await;
            return Err(DownloadError::Cancelled);
        }
        res = child.wait() => res,
    };

    let status = match wait_res {
        Ok(s) => s,
        Err(e) => {
            if let Some(h) = stderr_handle {
                h.abort();
            }
            let _ = tokio::fs::remove_file(temp_path).await;
            return Err(DownloadError::Io(e));
        }
    };

    let stderr_text = match stderr_handle {
        Some(h) => h.await.unwrap_or_default(),
        None => String::new(),
    };

    if !status.success() {
        let _ = tokio::fs::remove_file(temp_path).await;
        return Err(DownloadError::FfmpegFailed {
            code: status.code(),
            stderr: stderr_text,
        });
    }

    let meta = tokio::fs::metadata(temp_path).await.map_err(|e| {
        DownloadError::FfmpegFailed {
            code: status.code(),
            stderr: format!("output file missing after ffmpeg success ({e}): {stderr_text}"),
        }
    })?;

    if meta.len() == 0 {
        let _ = tokio::fs::remove_file(temp_path).await;
        return Err(DownloadError::FfmpegFailed {
            code: status.code(),
            stderr: format!("ffmpeg produced an empty output file: {stderr_text}"),
        });
    }

    Ok(())
}

/// Downloads an HLS (`.m3u8`) or DASH (`.mpd`) stream using `ffmpeg -c copy` into `output_path`.
pub async fn download_hls_or_dash(
    ffmpeg_path: &Path,
    url: &str,
    headers: &BTreeMap<String, String>,
    output_path: &Path,
    cancel_token: CancellationToken,
) -> Result<u64, DownloadError> {
    ensure_parent_dir(output_path)?;
    let temp_path = temp_output_path(output_path, "tmp");
    let _ = tokio::fs::remove_file(&temp_path).await;

    let mut cmd = Command::new(ffmpeg_path);
    cmd.arg("-y").arg("-nostdin");

    let formatted_headers = format_ffmpeg_headers(headers);
    if !formatted_headers.is_empty() {
        cmd.arg("-headers").arg(&formatted_headers);
    }

    cmd.arg("-i")
        .arg(url)
        .arg("-c")
        .arg("copy")
        .arg("-f")
        .arg("mp4")
        .arg(&temp_path);

    debug!(
        ffmpeg = %ffmpeg_path.display(),
        url,
        temp = %temp_path.display(),
        "spawning ffmpeg for HLS/DASH download"
    );

    run_ffmpeg_with_cancel(cmd, &temp_path, &cancel_token).await?;

    let final_size = tokio::fs::metadata(&temp_path).await?.len();
    tokio::fs::rename(&temp_path, output_path).await?;
    Ok(final_size)
}

/// Remuxes separate `video_path` and `audio_path` tracks into `output_path` using `ffmpeg -c copy`
/// without re-encoding, then deletes the intermediate track files on success.
pub async fn mux_video_audio(
    ffmpeg_path: &Path,
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
    cancel_token: CancellationToken,
) -> Result<u64, DownloadError> {
    ensure_parent_dir(output_path)?;
    let temp_path = temp_output_path(output_path, "mux.tmp");
    let _ = tokio::fs::remove_file(&temp_path).await;

    let mut cmd = Command::new(ffmpeg_path);
    cmd.arg("-y")
        .arg("-nostdin")
        .arg("-i")
        .arg(video_path)
        .arg("-i")
        .arg(audio_path)
        .arg("-c")
        .arg("copy")
        .arg("-f")
        .arg("mp4")
        .arg(&temp_path);

    debug!(
        ffmpeg = %ffmpeg_path.display(),
        video = %video_path.display(),
        audio = %audio_path.display(),
        out = %output_path.display(),
        "spawning ffmpeg for video+audio muxing"
    );

    run_ffmpeg_with_cancel(cmd, &temp_path, &cancel_token).await?;

    let final_size = tokio::fs::metadata(&temp_path).await?.len();
    tokio::fs::rename(&temp_path, output_path).await?;

    // Remove intermediate single-track files only after the muxed output is safely in place.
    if video_path != output_path {
        let _ = tokio::fs::remove_file(video_path).await;
    }
    if audio_path != output_path {
        let _ = tokio::fs::remove_file(audio_path).await;
    }

    Ok(final_size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_tmp_dir(name: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tool53_ffmpeg_unit_{name}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn discover_ffmpeg_priority_and_not_found() {
        let dir = make_tmp_dir("discover");
        let cfg_bin = dir.join("cfg_ffmpeg.exe");
        let env_bin = dir.join("env_ffmpeg.exe");
        let path_dir = dir.join("path_dir");
        let path_bin = path_dir.join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
        let local_app = dir.join("local_app");
        let winget_bin = local_app
            .join("Microsoft")
            .join("WinGet")
            .join("Links")
            .join("ffmpeg.exe");

        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(winget_bin.parent().unwrap()).unwrap();
        std::fs::write(&cfg_bin, b"dummy").unwrap();
        std::fs::write(&env_bin, b"dummy").unwrap();
        std::fs::write(&path_bin, b"dummy").unwrap();
        std::fs::write(&winget_bin, b"dummy").unwrap();

        let joined_path = std::env::join_paths([&path_dir]).unwrap();

        assert_eq!(
            discover_ffmpeg_with_sources(
                Some(&cfg_bin),
                Some(&env_bin),
                Some(&joined_path),
                Some(&local_app),
            )
            .unwrap(),
            cfg_bin
        );
        assert_eq!(
            discover_ffmpeg_with_sources(
                None,
                Some(&env_bin),
                Some(&joined_path),
                Some(&local_app),
            )
            .unwrap(),
            env_bin
        );
        assert_eq!(
            discover_ffmpeg_with_sources(None, None, Some(&joined_path), Some(&local_app)).unwrap(),
            path_bin
        );

        #[cfg(windows)]
        assert_eq!(
            discover_ffmpeg_with_sources(None, None, None, Some(&local_app)).unwrap(),
            winget_bin
        );

        assert!(matches!(
            discover_ffmpeg_with_sources(None, None, None, Some(&dir.join("missing"))),
            Err(DownloadError::FfmpegNotFound)
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

