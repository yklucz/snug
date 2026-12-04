use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use snug_archive_codecs::{Entry, EntryKind};

use crate::error::{Error, quoted};

fn drive(bytes: &[u8]) -> bool {
    matches!(bytes, [letter, b':', ..] if letter.is_ascii_alphabetic())
}

fn normalize(name: &OsStr) -> OsString {
    OsString::from_vec(
        name.as_bytes()
            .iter()
            .map(|&byte| if byte == b'\\' { b'/' } else { byte })
            .collect(),
    )
}

fn absolute_or_invalid(name: &[u8]) -> bool {
    name.starts_with(b"/") || drive(name) || name.contains(&0)
}

pub fn clean_parts(name: &OsStr) -> Result<Vec<OsString>, Error> {
    let name = normalize(name);
    if absolute_or_invalid(name.as_bytes()) {
        return Err(Error::unsafe_member(format!(
            "absolute or invalid path in member: {}",
            quoted(&name)
        )));
    }
    let mut parts = Vec::new();
    for part in name.as_bytes().split(|&byte| byte == b'/') {
        match part {
            b"" | b"." => continue,
            b".." => {
                return Err(Error::unsafe_member(format!(
                    "path traversal in member: {}",
                    quoted(&name)
                )));
            }
            _ => parts.push(OsStr::from_bytes(part).to_os_string()),
        }
    }
    if parts.first().is_some_and(|part| drive(part.as_bytes())) {
        return Err(Error::unsafe_member(format!(
            "absolute drive path in member: {}",
            quoted(&name)
        )));
    }
    Ok(parts)
}

pub fn validate_link(name: &OsStr, parts: &[OsString], target: &OsStr) -> Result<OsString, Error> {
    let link = normalize(target);
    if link.is_empty() || absolute_or_invalid(link.as_bytes()) {
        return Err(Error::unsafe_member(format!(
            "unsafe symlink target: {} -> {}",
            quoted(name),
            quoted(target)
        )));
    }
    let mut depth = parts.len().saturating_sub(1);
    for part in link.as_bytes().split(|&byte| byte == b'/') {
        match part {
            b"" | b"." => continue,
            b".." => {
                depth = depth.checked_sub(1).ok_or_else(|| {
                    Error::unsafe_member(format!(
                        "escaping symlink: {} -> {}",
                        quoted(name),
                        quoted(target)
                    ))
                })?;
            }
            _ => {
                clean_parts(OsStr::from_bytes(part))?;
                depth += 1;
            }
        }
    }
    Ok(link)
}

pub fn selected(name: &OsStr, members: &[OsString]) -> bool {
    members.is_empty() || members.iter().any(|member| member == name)
}

pub fn validate_structure(
    entries: &[Entry],
    members: &[OsString],
    strip: usize,
    store_links: bool,
) -> Result<Vec<Option<PathBuf>>, Error> {
    let mut outputs = HashMap::new();
    let mut parents = HashSet::new();
    let mut destinations = Vec::with_capacity(entries.len());
    for entry in entries {
        let parts = clean_parts(&entry.name)?;
        if entry.kind == EntryKind::Hardlink {
            let link = entry
                .link_target
                .as_deref()
                .unwrap_or_else(|| OsStr::new(""));
            clean_parts(link).map_err(|error| {
                Error::unsafe_member(format!(
                    "unsafe hardlink {} -> {}: {error}",
                    quoted(&entry.name),
                    quoted(link)
                ))
            })?;
        }
        let Some(parts) = parts
            .get(strip..)
            .filter(|parts| !parts.is_empty() && selected(&entry.name, members))
        else {
            destinations.push(None);
            continue;
        };
        if store_links
            && entry.kind == EntryKind::Symlink
            && let Some(link) = entry.link_target.as_deref()
        {
            validate_link(&entry.name, parts, link)?;
        }
        register(entry, parts, &mut outputs, &mut parents)?;
        destinations.push(Some(parts.iter().collect()));
    }
    Ok(destinations)
}

fn register(
    entry: &Entry,
    parts: &[OsString],
    outputs: &mut HashMap<Vec<OsString>, EntryKind>,
    parents: &mut HashSet<Vec<OsString>>,
) -> Result<(), Error> {
    let directory = entry.kind == EntryKind::Directory;
    if let Some(prior) = outputs.get(parts)
        && !(directory && *prior == EntryKind::Directory)
    {
        return Err(Error::unsafe_member(format!(
            "duplicate output path in archive: {}",
            quoted(&entry.name)
        )));
    }
    for length in 1..parts.len() {
        let parent = &parts[..length];
        if outputs
            .get(parent)
            .is_some_and(|kind| *kind != EntryKind::Directory)
        {
            return Err(Error::unsafe_member(format!(
                "member has a non-directory parent: {}",
                quoted(&entry.name)
            )));
        }
        parents.insert(parent.to_vec());
    }
    if !directory && parents.contains(parts) {
        return Err(Error::unsafe_member(format!(
            "member replaces an archive parent: {}",
            quoted(&entry.name)
        )));
    }
    outputs.insert(parts.to_vec(), entry.kind);
    Ok(())
}

pub fn validate_hardlinks(entries: &[Entry]) -> Result<(), Error> {
    let mut earlier = HashSet::new();
    for entry in entries {
        if entry.kind == EntryKind::Hardlink {
            let link = entry
                .link_target
                .as_deref()
                .unwrap_or_else(|| OsStr::new(""));
            if !earlier.contains(&clean_parts(link)?) {
                return Err(Error::archive(format!(
                    "hardlink {} has missing target {} among earlier archive members; obtain a complete copy of the archive",
                    quoted(&entry.name),
                    quoted(link)
                )));
            }
        }
        earlier.insert(clean_parts(&entry.name)?);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    pub entries: Option<u64>,
    pub total_bytes: Option<u64>,
    pub member_bytes: Option<u64>,
    pub ratio: Option<f64>,
}

pub struct Budget {
    limits: Limits,
    total: u128,
}

impl Budget {
    pub fn new(limits: Limits) -> Self {
        Self { limits, total: 0 }
    }

    pub fn preflight(&self, entries: &[Entry], members: &[OsString]) -> Result<(), Error> {
        let entries = entries
            .iter()
            .filter(|entry| selected(&entry.name, members));
        let count = entries.clone().count();
        if let Some(max) = self.limits.entries
            && count as u128 > u128::from(max)
        {
            return Err(Error::limit(format!(
                "archive contains {count} selected entries; limit is {max}"
            )));
        }
        let mut total = 0u128;
        for entry in entries {
            if matches!(entry.kind, EntryKind::Directory | EntryKind::Hardlink) {
                continue;
            }
            if let Some(size) = entry.size {
                total += u128::from(size);
                self.check_member(entry, u128::from(size))?;
            }
        }
        if let Some(max) = self.limits.total_bytes
            && total > u128::from(max)
        {
            return Err(Error::limit(format!(
                "selected archive payload declares {total} bytes; total limit is {max}"
            )));
        }
        Ok(())
    }

    pub fn consume(&mut self, entry: &Entry, previous: u128, count: usize) -> Result<(), Error> {
        let count = count as u128;
        self.check_member(entry, previous + count)?;
        if let Some(max) = self.limits.total_bytes
            && self.total + count > u128::from(max)
        {
            return Err(Error::limit(format!(
                "member {} exceeds total limit {max} bytes",
                quoted(&entry.name)
            )));
        }
        self.total += count;
        Ok(())
    }

    fn check_member(&self, entry: &Entry, size: u128) -> Result<(), Error> {
        if let Some(max) = self.limits.member_bytes
            && size > u128::from(max)
        {
            return Err(Error::limit(format!(
                "member {} exceeds file limit {max} bytes",
                quoted(&entry.name)
            )));
        }
        if let (Some(max), Some(compressed)) = (self.limits.ratio, entry.compressed_size)
            && (compressed == 0 && size != 0
                || compressed != 0 && size as f64 / compressed as f64 > max)
        {
            return Err(Error::limit(format!(
                "member {} exceeds compression ratio limit {max}",
                quoted(&entry.name)
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry {
            name: name.into(),
            size: Some(0),
            compressed_size: None,
            kind,
            link_target: None,
            mode: None,
            mtime: None,
        }
    }

    #[test]
    fn validation_applies_even_to_excluded_or_stripped_names() {
        let safe = entry("a/b", EntryKind::File);
        let escaped = entry("a/../c", EntryKind::File);
        let error = validate_structure(&[safe, escaped], &["a/b".into()], 1, false).unwrap_err();
        assert_eq!(error.status, 3);
        assert!(error.message.contains("path traversal"));
        assert!(clean_parts(OsStr::new("./C:/child")).is_err());
    }

    #[test]
    fn repeated_directories_can_share_a_path_and_files_cannot_be_parents() {
        let directory = entry("a/", EntryKind::Directory);
        let child = entry("a/b", EntryKind::File);
        assert!(
            validate_structure(&[directory.clone(), child.clone(), directory], &[], 0, true)
                .is_ok()
        );
        let file = entry("a", EntryKind::File);
        assert!(validate_structure(&[file.clone(), child.clone()], &[], 0, true).is_err());
        assert!(validate_structure(&[child, file], &[], 0, true).is_err());
    }

    #[test]
    fn budget_checks_selected_entries_and_actual_decoded_bytes() {
        let mut file = entry("f", EntryKind::File);
        file.size = None;
        let mut budget = Budget::new(Limits {
            entries: Some(1),
            total_bytes: Some(2),
            ..Limits::default()
        });
        assert!(budget.preflight(std::slice::from_ref(&file), &[]).is_ok());
        budget.consume(&file, 0, 2).unwrap();
        assert_eq!(budget.consume(&file, 2, 1).unwrap_err().status, 4);
    }
}
