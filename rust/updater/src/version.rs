use std::cmp::Ordering;

use crate::UpdateError;

#[derive(Debug)]
pub(super) struct Version<'a> {
    core: [&'a str; 3],
    prerelease: Option<&'a str>,
}

fn numeric(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn canonical_number(text: &str) -> bool {
    numeric(text) && (text.len() == 1 || !text.starts_with('0'))
}

fn valid_identifiers(parts: &str, prerelease: bool) -> bool {
    parts.split('.').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && (!prerelease || !numeric(part) || canonical_number(part))
    })
}

fn compare_numbers(left: &str, right: &str) -> Ordering {
    // Validated numbers have no leading zeroes. Length gives their magnitude,
    // even for version components larger than a machine integer.
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

impl<'a> Version<'a> {
    pub(super) fn parse(text: &'a str) -> Result<Self, UpdateError> {
        let invalid = || UpdateError::new("invalid semantic version");
        if text.len() > 128 {
            return Err(invalid());
        }
        let release = match text.split_once('+') {
            Some((release, build)) if valid_identifiers(build, false) => release,
            Some(_) => return Err(invalid()),
            None => text,
        };
        let (core, prerelease) = match release.split_once('-') {
            Some((core, pre)) if valid_identifiers(pre, true) => (core, Some(pre)),
            Some(_) => return Err(invalid()),
            None => (release, None),
        };
        let mut parts = core.split('.');
        let core = [
            parts.next().ok_or_else(invalid)?,
            parts.next().ok_or_else(invalid)?,
            parts.next().ok_or_else(invalid)?,
        ];
        if parts.next().is_some() || !core.iter().all(|part| canonical_number(part)) {
            return Err(invalid());
        }
        Ok(Self { core, prerelease })
    }

    pub(super) fn is_prerelease(&self) -> bool {
        self.prerelease.is_some()
    }

    pub(super) fn precedence(&self, other: &Self) -> Ordering {
        for (left, right) in self.core.iter().zip(other.core) {
            let order = compare_numbers(left, right);
            if order != Ordering::Equal {
                return order;
            }
        }
        match (self.prerelease, other.prerelease) {
            (Some(left), Some(right)) => compare_prereleases(left, right),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    }
}

fn compare_prereleases(left: &str, right: &str) -> Ordering {
    let mut right_parts = right.split('.');
    for left in left.split('.') {
        let Some(right) = right_parts.next() else {
            return Ordering::Greater;
        };
        let order = match (numeric(left), numeric(right)) {
            (true, true) => compare_numbers(left, right),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => left.cmp(right),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    if right_parts.next().is_some() {
        Ordering::Less
    } else {
        Ordering::Equal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semantic_precedence() {
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.9.0",
            "1.10.0",
            "9999999999999999999999999999999999999.0.0",
        ];
        for pair in ordered.windows(2) {
            let left = Version::parse(pair[0]).unwrap();
            let right = Version::parse(pair[1]).unwrap();
            assert_eq!(left.precedence(&right), Ordering::Less);
            assert_eq!(right.precedence(&left), Ordering::Greater);
        }
        assert_eq!(
            Version::parse("1.10.0+one")
                .unwrap()
                .precedence(&Version::parse("1.10.0+two").unwrap()),
            Ordering::Equal
        );
    }

    #[test]
    fn rejects_noncanonical_versions() {
        for invalid in [
            "",
            "v1.0.0",
            "1.2",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-01",
            "1.2.3-a..b",
            "1.2.3+",
            "1.2.3-",
            "1.2.3+build+extra",
            "1.2.3\n",
        ] {
            assert!(Version::parse(invalid).is_err(), "{invalid:?}");
        }
        assert!(Version::parse(&format!("1.0.0+{}", "a".repeat(124))).is_err());
    }
}
