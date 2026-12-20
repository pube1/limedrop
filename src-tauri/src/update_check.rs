//! Checks GitHub Releases for a newer Limedrop version.
//!
//! Only reads the public "latest release" endpoint. Nothing is downloaded or
//! installed automatically: the UI shows a banner linking to the release page.

use serde::{Deserialize, Serialize};

/// `owner/repo` on GitHub whose releases are checked.
pub const UPDATE_REPO: &str = "pube1/limedrop";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UpdateInfo {
    pub current_version: String,
    /// None when the check could not reach GitHub (offline, private repo, rate limit...).
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub release_url: Option<String>,
    pub download_url: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

/// "v1.2.3", "1.2", "1.2.3-beta" → [1, 2, 3]. None if it does not start with a number.
pub fn parse_version(raw: &str) -> Option<Vec<u64>> {
    let core = raw.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    let mut parts = parts.filter(|p| !p.is_empty())?;
    while parts.len() < 3 {
        parts.push(0);
    }
    Some(parts)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

fn unknown() -> UpdateInfo {
    UpdateInfo {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: None,
        update_available: false,
        release_url: None,
        download_url: None,
        notes: None,
    }
}

fn info_from_release(release: Release) -> UpdateInfo {
    if release.draft || release.prerelease {
        return unknown();
    }
    let latest = release.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    let download_url = release
        .assets
        .iter()
        .find(|a| a.name.to_lowercase().ends_with("-setup.exe"))
        .map(|a| a.browser_download_url.clone());
    let notes = release
        .body
        .map(|b| b.chars().take(600).collect::<String>())
        .filter(|b| !b.trim().is_empty());
    UpdateInfo {
        current_version: CURRENT_VERSION.to_string(),
        update_available: is_newer(&latest, CURRENT_VERSION),
        latest_version: Some(latest),
        release_url: Some(release.html_url),
        download_url,
        notes,
    }
}

pub async fn check_for_update() -> UpdateInfo {
    let url = format!("https://api.github.com/repos/{UPDATE_REPO}/releases/latest");
    let client = match reqwest::Client::builder()
        .user_agent(concat!("Limedrop/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(_) => return unknown(),
    };
    let response = match client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return unknown(),
    };
    match response.json::<Release>().await {
        Ok(release) => info_from_release(release),
        Err(_) => unknown(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("nightly", "0.1.0"));
        assert_eq!(parse_version("v1.2.3-beta.1"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn reads_a_github_release() {
        let release: Release = serde_json::from_str(
            r#"{"tag_name":"v99.0.0","html_url":"https://github.com/o/r/releases/tag/v99.0.0",
                "body":"Fixes","draft":false,"prerelease":false,
                "assets":[{"name":"Limedrop_99.0.0_x64-setup.exe","browser_download_url":"https://x/setup.exe"}]}"#,
        )
        .unwrap();
        let info = info_from_release(release);
        assert!(info.update_available);
        assert_eq!(info.latest_version.as_deref(), Some("99.0.0"));
        assert_eq!(info.download_url.as_deref(), Some("https://x/setup.exe"));
    }
}
