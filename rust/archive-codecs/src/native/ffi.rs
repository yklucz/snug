//! The libarchive 3.x API used by the reader and writer.

use libc::{c_char, c_int, c_long, c_uint, c_void, mode_t, size_t, ssize_t, time_t};

#[repr(C)]
pub struct Archive {
    _private: [u8; 0],
}

#[repr(C)]
pub struct Entry {
    _private: [u8; 0],
}

pub const EOF: c_int = 1;
pub const OK: c_int = 0;
pub const WARN: c_int = -20;
pub const FILTER_GZIP: c_int = 1;
pub const FILTER_BZIP2: c_int = 2;
pub const FILTER_LZMA: c_int = 5;
pub const FILTER_XZ: c_int = 6;
pub const FILTER_RPM: c_int = 8;
pub const FORMAT_MASK: c_int = 0xff0000;
pub const FORMAT_CPIO: c_int = 0x10000;
pub const FORMAT_TAR: c_int = 0x30000;
pub const FORMAT_ISO: c_int = 0x40000;
pub const FORMAT_ZIP: c_int = 0x50000;
pub const FORMAT_AR: c_int = 0x70000;
pub const FORMAT_RAW: c_int = 0x90000;
pub const FORMAT_XAR: c_int = 0xa0000;
pub const FORMAT_LHA: c_int = 0xb0000;
pub const FORMAT_CAB: c_int = 0xc0000;
pub const FORMAT_RAR: c_int = 0xd0000;
pub const FORMAT_7ZIP: c_int = 0xe0000;
pub const FORMAT_WARC: c_int = 0xf0000;
pub const FORMAT_RAR5: c_int = 0x100000;

unsafe extern "C" {
    pub fn archive_version_string() -> *const c_char;
    pub fn archive_error_string(archive: *mut Archive) -> *const c_char;
    pub fn archive_format(archive: *mut Archive) -> c_int;
    pub fn archive_filter_count(archive: *mut Archive) -> c_int;
    pub fn archive_filter_code(archive: *mut Archive, index: c_int) -> c_int;

    pub fn archive_read_new() -> *mut Archive;
    pub fn archive_read_free(archive: *mut Archive) -> c_int;
    pub fn archive_read_support_filter_all(archive: *mut Archive) -> c_int;
    pub fn archive_read_support_filter_by_code(archive: *mut Archive, code: c_int) -> c_int;
    pub fn archive_read_support_format_all(archive: *mut Archive) -> c_int;
    pub fn archive_read_support_format_by_code(archive: *mut Archive, code: c_int) -> c_int;
    pub fn archive_read_set_format(archive: *mut Archive, code: c_int) -> c_int;
    pub fn archive_read_append_filter(archive: *mut Archive, code: c_int) -> c_int;
    pub fn archive_read_add_passphrase(archive: *mut Archive, password: *const c_char) -> c_int;
    pub fn archive_read_open_fd(archive: *mut Archive, fd: c_int, block_size: size_t) -> c_int;
    pub fn archive_read_next_header(archive: *mut Archive, entry: *mut *mut Entry) -> c_int;
    pub fn archive_read_has_encrypted_entries(archive: *mut Archive) -> c_int;
    pub fn archive_read_data(archive: *mut Archive, data: *mut c_void, size: size_t) -> ssize_t;
    pub fn archive_read_close(archive: *mut Archive) -> c_int;

    pub fn archive_entry_pathname_utf8(entry: *mut Entry) -> *const c_char;
    pub fn archive_entry_pathname(entry: *mut Entry) -> *const c_char;
    pub fn archive_entry_hardlink_utf8(entry: *mut Entry) -> *const c_char;
    pub fn archive_entry_hardlink(entry: *mut Entry) -> *const c_char;
    pub fn archive_entry_symlink_utf8(entry: *mut Entry) -> *const c_char;
    pub fn archive_entry_symlink(entry: *mut Entry) -> *const c_char;
    pub fn archive_entry_size_is_set(entry: *mut Entry) -> c_int;
    pub fn archive_entry_size(entry: *mut Entry) -> i64;
    pub fn archive_entry_mode(entry: *mut Entry) -> mode_t;
    pub fn archive_entry_mtime_is_set(entry: *mut Entry) -> c_int;
    pub fn archive_entry_mtime(entry: *mut Entry) -> time_t;
    pub fn archive_entry_mtime_nsec(entry: *mut Entry) -> c_long;

    pub fn archive_write_new() -> *mut Archive;
    pub fn archive_write_free(archive: *mut Archive) -> c_int;
    pub fn archive_write_fail(archive: *mut Archive) -> c_int;
    pub fn archive_write_set_format_pax(archive: *mut Archive) -> c_int;
    pub fn archive_write_set_format_cpio_newc(archive: *mut Archive) -> c_int;
    pub fn archive_write_set_format_ar_bsd(archive: *mut Archive) -> c_int;
    pub fn archive_write_set_format_zip(archive: *mut Archive) -> c_int;
    pub fn archive_write_set_format_raw(archive: *mut Archive) -> c_int;
    pub fn archive_write_add_filter(archive: *mut Archive, code: c_int) -> c_int;
    pub fn archive_write_set_filter_option(
        archive: *mut Archive,
        module: *const c_char,
        name: *const c_char,
        value: *const c_char,
    ) -> c_int;
    pub fn archive_write_set_bytes_in_last_block(archive: *mut Archive, size: c_int) -> c_int;
    pub fn archive_write_open_fd(archive: *mut Archive, fd: c_int) -> c_int;
    pub fn archive_write_header(archive: *mut Archive, entry: *mut Entry) -> c_int;
    pub fn archive_write_data(archive: *mut Archive, data: *const c_void, size: size_t) -> ssize_t;
    pub fn archive_write_finish_entry(archive: *mut Archive) -> c_int;
    pub fn archive_write_close(archive: *mut Archive) -> c_int;

    pub fn archive_entry_new() -> *mut Entry;
    pub fn archive_entry_free(entry: *mut Entry);
    pub fn archive_entry_set_pathname(entry: *mut Entry, name: *const c_char);
    pub fn archive_entry_set_filetype(entry: *mut Entry, kind: c_uint);
    pub fn archive_entry_set_perm(entry: *mut Entry, perm: mode_t);
    pub fn archive_entry_set_size(entry: *mut Entry, size: i64);
    pub fn archive_entry_set_mtime(entry: *mut Entry, time_sec: time_t, time_nsec: c_long);
    pub fn archive_entry_set_symlink(entry: *mut Entry, target: *const c_char);
    pub fn archive_entry_set_hardlink(entry: *mut Entry, target: *const c_char);
}
