use std::collections::BTreeMap;

use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE,
};
use reqwest::{Client, Response, StatusCode};
use url::Url;

use crate::error::DownloadError;

#[derive(Debug)]
pub enum ProbeResult {
    Ranged {
        total_size: u64,
        etag: Option<String>,
        last_modified: Option<String>,
        active_url: String,
    },
    SingleStream {
        total_size: Option<u64>,
        etag: Option<String>,
        last_modified: Option<String>,
        active_url: String,
        response: Option<Response>,
    },
}

impl ProbeResult {
    pub fn active_url(&self) -> &str {
        match self {
            Self::Ranged { active_url, .. } | Self::SingleStream { active_url, .. } => active_url,
        }
    }

    pub fn total_size(&self) -> Option<u64> {
        match self {
            Self::Ranged { total_size, .. } => Some(*total_size),
            Self::SingleStream { total_size, .. } => *total_size,
        }
    }

    pub fn etag(&self) -> Option<&str> {
        match self {
            Self::Ranged { etag, .. } | Self::SingleStream { etag, .. } => etag.as_deref(),
        }
    }

    pub fn last_modified(&self) -> Option<&str> {
        match self {
            Self::Ranged { last_modified, .. } | Self::SingleStream { last_modified, .. } => {
                last_modified.as_deref()
            }
        }
    }

    pub fn supports_ranges(&self) -> bool {
        matches!(self, Self::Ranged { .. })
    }
}

/// Parses the `<total>` field from a `Content-Range` header such as `bytes 0-0/15728640`.
/// Returns `None` if `<total>` is `*`, missing, or non-numeric.
pub fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let trimmed = header_val.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("bytes") {
        return None;
    }
    let rest = trimmed[5..].trim_start();
    let (_range_part, total_part) = rest.split_once('/')?;
    let total_str = total_part.trim();
    if total_str == "*" || total_str.is_empty() {
        return None;
    }
    total_str.parse::<u64>().ok()
}

pub(crate) fn build_header_map(
    headers: &BTreeMap<String, String>,
) -> Result<HeaderMap, DownloadError> {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        let clean_key = k.trim();
        if clean_key.is_empty() {
            continue;
        }
        let lower = clean_key.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "range" | "if-range" | "host" | "content-length"
        ) {
            continue;
        }
        let name = HeaderName::from_bytes(clean_key.as_bytes())
            .map_err(|e| DownloadError::InvalidHeader(format!("{clean_key}: {e}")))?;
        let clean_val = v.replace(['\r', '\n'], "");
        let value = HeaderValue::from_str(&clean_val)
            .map_err(|e| DownloadError::InvalidHeader(format!("{clean_key}: {e}")))?;
        map.insert(name, value);
    }
    Ok(map)
}

fn validate_http_url(raw: &str) -> Result<(), DownloadError> {
    let parsed = Url::parse(raw).map_err(|e| DownloadError::InvalidUrl(format!("{raw}: {e}")))?;
    match parsed.scheme() {
        "http" | "https" => Ok(()),
        other => Err(DownloadError::InvalidUrl(format!(
            "unsupported scheme '{other}'"
        ))),
    }
}

fn extract_header_string(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn plain_get_single_stream(
    client: &Client,
    url: &str,
    base_headers: &HeaderMap,
    fallback_etag: Option<String>,
    fallback_last_modified: Option<String>,
) -> Result<ProbeResult, DownloadError> {
    let resp = client.get(url).headers(base_headers.clone()).send().await?;
    let status = resp.status();
    if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
        return Err(DownloadError::link_expired(status.as_u16()));
    }
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        return Err(DownloadError::RangeNotSatisfied);
    }
    if !status.is_success() {
        return Err(DownloadError::HttpStatus {
            status: status.as_u16(),
            url: url.to_string(),
        });
    }

    let etag = extract_header_string(resp.headers(), ETAG).or(fallback_etag);
    let last_modified =
        extract_header_string(resp.headers(), LAST_MODIFIED).or(fallback_last_modified);
    let total_size = resp.content_length();

    Ok(ProbeResult::SingleStream {
        total_size,
        etag,
        last_modified,
        active_url: url.to_string(),
        response: Some(resp),
    })
}

/// Probes `url` using `GET` with `Range: bytes=0-0` (and optional `If-Range: <validator>`).
/// If `403` or `410` is received and `fallback_url` is provided, retries once with `fallback_url`.
pub async fn probe_url(
    client: &Client,
    url: &str,
    fallback_url: Option<&str>,
    headers: &BTreeMap<String, String>,
    if_range: Option<&str>,
) -> Result<ProbeResult, DownloadError> {
    validate_http_url(url)?;
    if let Some(fb) = fallback_url.filter(|s| !s.trim().is_empty()) {
        validate_http_url(fb)?;
    }

    let base_headers = build_header_map(headers)?;
    let mut current_url = url.to_string();
    let mut tried_fallback = false;

    loop {
        let mut req_headers = base_headers.clone();
        req_headers.insert(RANGE, HeaderValue::from_static("bytes=0-0"));
        if let Some(validator) = if_range.map(str::trim).filter(|s| !s.is_empty()) {
            let val = HeaderValue::from_str(validator)
                .map_err(|e| DownloadError::InvalidHeader(format!("if-range: {e}")))?;
            req_headers.insert(IF_RANGE, val);
        }

        let resp = client
            .get(&current_url)
            .headers(req_headers)
            .send()
            .await?;
        let status = resp.status();

        if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
            if !tried_fallback {
                if let Some(fb) = fallback_url.map(str::trim).filter(|s| !s.is_empty()) {
                    if fb != current_url {
                        tried_fallback = true;
                        current_url = fb.to_string();
                        continue;
                    }
                }
            }
            return Err(DownloadError::link_expired(status.as_u16()));
        }

        let etag = extract_header_string(resp.headers(), ETAG);
        let last_modified = extract_header_string(resp.headers(), LAST_MODIFIED);

        if status == StatusCode::PARTIAL_CONTENT {
            let total = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_total);

            if let Some(total_size) = total.filter(|&t| t > 0) {
                return Ok(ProbeResult::Ranged {
                    total_size,
                    etag,
                    last_modified,
                    active_url: current_url,
                });
            }

            // Server returned 206 with `bytes 0-0/*` or missing Content-Range:
            // fall back to plain GET without Range so the returned stream has the full payload.
            drop(resp);
            return plain_get_single_stream(
                client,
                &current_url,
                &base_headers,
                etag,
                last_modified,
            )
            .await;
        }

        if status == StatusCode::OK {
            let total_size = resp.content_length();
            return Ok(ProbeResult::SingleStream {
                total_size,
                etag,
                last_modified,
                active_url: current_url,
                response: Some(resp),
            });
        }

        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            drop(resp);
            return plain_get_single_stream(
                client,
                &current_url,
                &base_headers,
                etag,
                last_modified,
            )
            .await;
        }

        if status.is_success() {
            let total_size = resp.content_length();
            return Ok(ProbeResult::SingleStream {
                total_size,
                etag,
                last_modified,
                active_url: current_url,
                response: Some(resp),
            });
        }

        return Err(DownloadError::HttpStatus {
            status: status.as_u16(),
            url: current_url,
        });
    }
}
