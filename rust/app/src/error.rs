use std::ffi::{OsStr, OsString};
use std::fmt::{self, Write};
use std::io;

use snug_archive_codecs::{CodecError, ErrorKind};

#[derive(Clone, Debug)]
pub struct Error {
    pub status: u8,
    pub message: String,
    pub context: Option<(&'static str, OsString)>,
    pub trusted_message: bool,
    pub output: bool,
}

impl Error {
    pub fn archive(message: impl Into<String>) -> Self {
        Self {
            status: 2,
            message: message.into(),
            context: None,
            trusted_message: false,
            output: false,
        }
    }

    pub fn unsafe_member(message: impl Into<String>) -> Self {
        Self {
            status: 3,
            ..Self::archive(message)
        }
    }

    pub fn limit(message: impl Into<String>) -> Self {
        Self {
            status: 4,
            ..Self::archive(message)
        }
    }

    pub fn trusted(message: &'static str) -> Self {
        Self {
            trusted_message: true,
            ..Self::archive(message)
        }
    }

    pub fn at(mut self, label: &'static str, path: &OsStr) -> Self {
        self.context = Some((label, path.to_owned()));
        self
    }

    pub fn filesystem(error: io::Error, output: bool) -> Self {
        let message = match error.kind() {
            io::ErrorKind::NotFound => "file or directory does not exist; check the path",
            io::ErrorKind::PermissionDenied if output => {
                "permission denied; choose a writable destination"
            }
            io::ErrorKind::PermissionDenied => "permission denied; check the file permissions",
            io::ErrorKind::StorageFull => {
                "no space left on the device; free space or choose another destination"
            }
            io::ErrorKind::NotADirectory => {
                "a path component is not a directory; choose a directory path"
            }
            io::ErrorKind::ReadOnlyFilesystem => {
                "destination is read-only; choose a writable destination"
            }
            _ => {
                return Self {
                    output,
                    ..Self::from(error)
                };
            }
        };
        Self {
            output,
            ..Self::trusted(message)
        }
    }

    pub fn payload(error: io::Error, name: &OsStr) -> Self {
        let mapped = error
            .get_ref()
            .and_then(|reason| reason.downcast_ref::<Self>());
        let result = match mapped {
            Some(reason) => reason.clone(),
            None if error.kind() == io::ErrorKind::UnexpectedEof => {
                Self::trusted("archive is truncated; obtain a complete copy")
            }
            None => error.into(),
        };
        result.at("member", name)
    }

    pub fn password_required() -> Self {
        Self::trusted("archive requires a password; use --password or --password-file")
    }

    pub fn incorrect_password() -> Self {
        Self::trusted("incorrect password; check the password and try again")
    }

    pub fn report(error: io::Error) -> Self {
        let closed = error.kind() == io::ErrorKind::BrokenPipe;
        let mut result = Self::from(error);
        if closed {
            result.status = 0;
        }
        result
    }
}

impl fmt::Display for Error {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        let mut result = Self::archive(error.to_string());
        if error.kind() == io::ErrorKind::Interrupted {
            result.status = 130;
        }
        result
    }
}

impl From<CodecError> for Error {
    fn from(error: CodecError) -> Self {
        match error.kind() {
            ErrorKind::PasswordRequired => Self::password_required(),
            ErrorKind::IncorrectPassword => Self::incorrect_password(),
            _ => Self::archive(error.to_string()),
        }
    }
}

pub fn terminal_text(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\x00'..='\x1f' | '\x7f'..='\u{9f}' => {
                let _ = write!(result, "\\x{:02x}", u32::from(character));
            }
            _ => result.push(character),
        }
    }
    result
}

pub fn quoted(text: &OsStr) -> String {
    let text = text.to_string_lossy();
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::with_capacity(text.len() + 2);
    result.push(quote);
    for character in text.chars() {
        match character {
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            '\\' => result.push_str("\\\\"),
            character if character == quote => {
                result.push('\\');
                result.push(character);
            }
            '\x00'..='\x1f' | '\x7f'..='\u{9f}' => {
                let _ = write!(result, "\\x{:02x}", u32::from(character));
            }
            _ => result.push(character),
        }
    }
    result.push(quote);
    result
}
