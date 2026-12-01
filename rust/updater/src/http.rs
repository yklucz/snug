use std::io::{self, Read};
use std::time::{Duration, Instant};

use ureq::http::Uri;

use crate::{API_URL, UpdateError};

const GITHUB_HOSTS: [&str; 4] = [
    "api.github.com",
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];
const MAX_REDIRECTS: usize = 5;

pub(super) trait Transport {
    fn get(&self, url: &str, timeout: Duration) -> Result<Box<dyn Read>, UpdateError>;
}

pub(super) struct GitHub;

fn allowed_uri(url: &str) -> Option<Uri> {
    if url
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '\\' | '#'))
    {
        return None;
    }
    let uri = url.parse::<Uri>().ok()?;
    let authority = uri.authority()?.as_str();
    let host = uri.host()?;
    let official = GITHUB_HOSTS
        .iter()
        .any(|candidate| host.eq_ignore_ascii_case(candidate));
    let valid_authority = authority.eq_ignore_ascii_case(host)
        || authority
            .strip_suffix(":443")
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(host));
    if uri.scheme_str() == Some("https") && official && valid_authority {
        Some(uri)
    } else {
        None
    }
}

fn redirect_uri(from: &Uri, location: &str) -> Option<Uri> {
    if location.starts_with("//") {
        allowed_uri(&format!("https:{location}"))
    } else if location.starts_with('/') {
        allowed_uri(&format!("https://{}{location}", from.authority()?))
    } else {
        allowed_uri(location)
    }
}

pub(super) fn read_error(error: io::Error) -> UpdateError {
    if matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        timeout_error()
    } else {
        UpdateError::new("network unavailable")
    }
}

fn timeout_error() -> UpdateError {
    UpdateError::new("network request timed out")
}

fn request_error(error: ureq::Error) -> UpdateError {
    match error {
        ureq::Error::Timeout(_) => timeout_error(),
        ureq::Error::Io(error) => read_error(error),
        _ => UpdateError::new("network unavailable"),
    }
}

fn status_error(status: u16) -> UpdateError {
    match status {
        403 | 429 => UpdateError::new("GitHub rate limit reached; try again later"),
        404 => UpdateError::new("no published stable GitHub release is available"),
        _ => UpdateError::new(format!("GitHub returned HTTP {status}")),
    }
}

impl Transport for GitHub {
    fn get(&self, url: &str, timeout: Duration) -> Result<Box<dyn Read>, UpdateError> {
        let redirect_error =
            || UpdateError::new("update redirects require an official GitHub HTTPS host");
        let mut target = allowed_uri(url).ok_or_else(|| {
            UpdateError::new("update requests require an official GitHub HTTPS host")
        })?;
        let start = Instant::now();
        let accept = if url == API_URL {
            "application/vnd.github+json"
        } else {
            "application/octet-stream"
        };
        for _ in 0..=MAX_REDIRECTS {
            let remaining = timeout
                .checked_sub(start.elapsed())
                .ok_or_else(timeout_error)?;
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .https_only(true)
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_global(Some(remaining))
                .build()
                .into();
            let response = agent
                .get(target.clone())
                .header("User-Agent", "Snug-update")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("Accept", accept)
                .call()
                .map_err(request_error)?;
            if response.status().is_success() {
                return Ok(Box::new(response.into_body().into_reader()));
            }
            if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Err(status_error(response.status().as_u16()));
            }
            let location = response
                .headers()
                .get("Location")
                .and_then(|header| header.to_str().ok())
                .ok_or_else(redirect_error)?;
            target = redirect_uri(&target, location).ok_or_else(redirect_error)?;
        }
        Err(UpdateError::new("too many GitHub update redirects"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_hosts_exclude_credentials_non_https_and_nonstandard_ports() {
        for url in [
            "http://github.com/asset",
            "https://github.com.attacker.example/asset",
            "https://github.com@attacker.example/asset",
            "https://attacker.example@github.com/asset",
            "https://github.com:8443/asset",
            "https://github.com\\@attacker.example/asset",
            "https://github.com/white space",
        ] {
            assert!(allowed_uri(url).is_none(), "{url}");
        }
        assert!(allowed_uri("https://github.com:443/asset").is_some());
        assert!(
            allowed_uri("https://release-assets.githubusercontent.com/asset?signature=x").is_some()
        );
    }

    #[test]
    fn each_redirect_target_is_checked_before_use() {
        let initial = allowed_uri(API_URL).unwrap();
        assert_eq!(
            redirect_uri(&initial, "/new/path").unwrap().host(),
            Some("api.github.com")
        );
        assert!(redirect_uri(&initial, "//unofficial.example/path").is_none());
        assert!(
            redirect_uri(
                &initial,
                "https://objects.githubusercontent.com/objects/123"
            )
            .is_some()
        );
    }
}
