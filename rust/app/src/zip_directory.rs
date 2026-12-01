//! ZIP central directory records retain archive order, including repeated names.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use snug_archive_codecs::{Entry, EntryKind};

use crate::error::Error;

const CP437: &str = concat!(
    "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒ",
    "áíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐",
    "└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀",
    "αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}",
);

pub struct Record {
    pub entry: Entry,
    pub header_start: u64,
    pub method: u16,
    pub encrypted: bool,
}

fn malformed() -> Error {
    Error::archive("ZIP archive is corrupt or truncated; obtain a complete copy")
}

fn name(bytes: Vec<u8>, utf8: bool) -> Result<OsString, Error> {
    let name = if utf8 || bytes.is_ascii() {
        String::from_utf8(bytes).map_err(|_| malformed())?
    } else {
        let high: Vec<char> = CP437.chars().collect();
        bytes
            .into_iter()
            .map(|byte| {
                if byte.is_ascii() {
                    char::from(byte)
                } else {
                    high[usize::from(byte - 0x80)]
                }
            })
            .collect()
    };
    Ok(name.into())
}

fn size_field(next: &mut &[u8], ordinary: u32) -> Result<u64, Error> {
    if ordinary != u32::MAX {
        return Ok(u64::from(ordinary));
    }
    let (bytes, remainder) = next.split_first_chunk::<8>().ok_or_else(malformed)?;
    *next = remainder;
    Ok(u64::from_le_bytes(*bytes))
}

fn sizes(mut extra: &[u8], size: u32, compressed: u32) -> Result<(u64, u64), Error> {
    if size != u32::MAX && compressed != u32::MAX {
        return Ok((size.into(), compressed.into()));
    }
    while let Some((header, rest)) = extra.split_first_chunk::<4>() {
        let length = usize::from(u16::from_le_bytes([header[2], header[3]]));
        let (mut data, remainder) = rest.split_at_checked(length).ok_or_else(malformed)?;
        if header[..2] == [1, 0] {
            return Ok((
                size_field(&mut data, size)?,
                size_field(&mut data, compressed)?,
            ));
        }
        extra = remainder;
    }
    Err(malformed())
}

#[derive(Default)]
struct ZipTimes {
    cached: Option<((u16, u16), f64)>,
}

impl ZipTimes {
    fn get(&mut self, date: u16, time: u16) -> Option<f64> {
        if let Some((key, value)) = self.cached
            && key == (date, time)
        {
            return Some(value);
        }
        self.cached = None;
        // SAFETY: Zero initializes the C structure before its input fields are assigned.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let fields = (
            i32::from(date >> 9) + 80,
            i32::from((date >> 5) & 15) - 1,
            i32::from(date & 31),
            i32::from(time >> 11),
            i32::from((time >> 5) & 63),
            i32::from(time & 31) * 2,
        );
        (
            tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec,
        ) = fields;
        tm.tm_isdst = -1;
        tm.tm_wday = -1;
        // SAFETY: tm is live and writable. mktime updates it with the normalized local time.
        let value = unsafe { libc::mktime(&mut tm) } as f64;
        if value == -1.0 && tm.tm_wday == -1 {
            return None;
        }
        if (
            tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec,
        ) == fields
        {
            self.cached = Some(((date, time), value));
        }
        Some(value)
    }
}

pub fn read(path: &Path, start: u64) -> Result<Vec<Record>, Error> {
    let mut file = BufReader::new(File::open(path)?);
    file.seek(SeekFrom::Start(start))?;
    let mut records = Vec::new();
    let mut timestamps = ZipTimes::default();
    loop {
        let header_start = file.stream_position()?;
        let mut header = [0; 46];
        match file.read_exact(&mut header[..4]) {
            Ok(()) if header[..4] == *b"PK\x01\x02" => (),
            Ok(()) => return Ok(records),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Err(malformed()),
            Err(error) => return Err(error.into()),
        }
        file.read_exact(&mut header[4..]).map_err(|_| malformed())?;
        let short = |offset: usize| u16::from_le_bytes([header[offset], header[offset + 1]]);
        let long = |offset: usize| {
            u32::from_le_bytes([
                header[offset],
                header[offset + 1],
                header[offset + 2],
                header[offset + 3],
            ])
        };
        let mut filename = vec![0; usize::from(short(28))];
        let mut extra = vec![0; usize::from(short(30))];
        file.read_exact(&mut filename).map_err(|_| malformed())?;
        file.read_exact(&mut extra).map_err(|_| malformed())?;
        file.seek(SeekFrom::Current(i64::from(short(32))))?;

        let flags = short(8);
        let directory_name = filename
            .split(|&byte| byte == 0)
            .next()
            .is_some_and(|part| part.ends_with(b"/"));
        let name = name(filename, flags & (1 << 11) != 0)?;
        let mode = long(38) >> 16;
        let kind = match mode & 0o170000 {
            0o120000 => EntryKind::Symlink,
            0o040000 => EntryKind::Directory,
            _ if directory_name => EntryKind::Directory,
            0 | 0o100000 => EntryKind::File,
            _ => EntryKind::Special,
        };
        let (size, compressed_size) = sizes(&extra, long(24), long(20))?;
        records.push(Record {
            entry: Entry {
                name,
                size: Some(size),
                compressed_size: Some(compressed_size),
                kind,
                link_target: None,
                mode: (mode != 0).then_some(mode & 0o7777),
                mtime: timestamps.get(short(14), short(12)),
            },
            header_start,
            method: short(10),
            encrypted: flags & 1 != 0,
        });
    }
}
