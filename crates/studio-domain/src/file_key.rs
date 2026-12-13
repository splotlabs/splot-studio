// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The key of a file: the path by which the app and the engine name the
//! file that a path names now. Every reader that the app keys evidence by
//! uses this one rule, so one file has one key. The caller does the file
//! system calls and gives their results.

use std::io;
use std::path::{Path, PathBuf};

/// The key of the file that `asked` names now. `canonical` is the result of
/// `std::fs::canonicalize(asked)`, and `opens` tells whether the file at
/// `asked` exists (for example `std::fs::metadata(asked).is_ok()`).
///
/// On Windows the key is the plain form of the canonical path when that
/// form names the same file. Some volumes open a file that canonicalize
/// cannot resolve, for example RAM disks and cloud or network file systems
/// on Windows (rust-lang/rust#48249). Such a file has the lexical absolute
/// path as its key, without `.` parts and repeated separators. Limit:
/// other spellings of that file and links to it are then other files.
///
/// # Errors
///
/// The error of `canonical` when the file does not exist: `NotFound` or
/// `NotADirectory` mean that `asked` names no file, and another error
/// means that the file cannot be read. Also the error of the absolute
/// path, when Studio cannot get the current folder for a relative `asked`.
pub fn file_key(
    asked: &Path,
    canonical: io::Result<PathBuf>,
    opens: impl FnOnce() -> bool,
) -> io::Result<PathBuf> {
    match canonical {
        #[cfg(windows)]
        Ok(file) => Ok(plain(file)),
        #[cfg(not(windows))]
        Ok(file) => Ok(file),
        Err(_) if opens() => std::path::absolute(asked),
        Err(error) => Err(error),
    }
}

/// The plain form of the verbatim path that `canonicalize` gives on
/// Windows, when the plain form names the same file. The media tools and the
/// messages then get the usual form of the path.
#[cfg(windows)]
fn plain(file: PathBuf) -> PathBuf {
    use std::path::{Component, Prefix};

    let verbatim = matches!(
        file.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..))
    );
    if !verbatim {
        return file;
    }
    file.to_str()
        .and_then(plain_windows_path)
        .map_or(file, PathBuf::from)
}

/// The plain form of the verbatim Windows path `verbatim`:
/// `\\?\C:\a` gives `C:\a` and `\\?\UNC\server\share\a` gives
/// `\\server\share\a`. `None` when the plain form would not name the
/// same file: Windows removes a trailing dot or space of a component,
/// gives a device for a reserved name, splits at `/`, and limits a plain
/// path to `MAX_PATH`.
#[cfg(any(windows, test))]
fn plain_windows_path(verbatim: &str) -> Option<String> {
    // MAX_PATH less the terminating NUL, in UTF-16 units.
    const LONGEST: usize = 259;
    let (plain, components) = if let Some(rest) = verbatim.strip_prefix(r"\\?\UNC\") {
        (format!(r"\\{rest}"), rest)
    } else {
        let rest = verbatim.strip_prefix(r"\\?\")?;
        let drive = rest.get(..3)?;
        let mut letter = drive.chars();
        let is_drive =
            letter.next().is_some_and(|c| c.is_ascii_alphabetic()) && letter.as_str() == r":\";
        if !is_drive {
            return None;
        }
        (rest.to_owned(), &rest[3..])
    };
    let valid = |component: &str| {
        !component.is_empty()
            && component != "."
            && component != ".."
            && !component.ends_with(['.', ' '])
            && !component
                .chars()
                .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '|' | '?' | '*'))
            && !reserved(component)
    };
    // A drive root has no component after the drive.
    let all_valid = components.is_empty() || components.split('\\').all(valid);
    (all_valid && plain.encode_utf16().count() <= LONGEST).then_some(plain)
}

/// Whether Windows gives a device for the plain path component `name`.
#[cfg(any(windows, test))]
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => ["COM", "LPT"].iter().any(|device| {
            upper.strip_prefix(device).is_some_and(|number| {
                matches!(
                    number,
                    "1" | "2"
                        | "3"
                        | "4"
                        | "5"
                        | "6"
                        | "7"
                        | "8"
                        | "9"
                        | "\u{b9}"
                        | "\u{b2}"
                        | "\u{b3}"
                )
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::MAIN_SEPARATOR;

    use super::{file_key, plain_windows_path};

    #[test]
    fn a_file_that_canonicalize_cannot_resolve_has_its_absolute_path_as_key() -> io::Result<()> {
        let folder = std::env::current_dir()?;
        let fails = || Err(io::Error::other("no final path"));
        let key = |asked: std::path::PathBuf| file_key(&asked, fails(), || true).ok();
        let expected = Some(folder.join("a.y4m"));
        assert_eq!(key(folder.join("a.y4m")), expected);
        assert_eq!(key(folder.join(".").join("a.y4m")), expected);
        let doubled = format!("{}{MAIN_SEPARATOR}{MAIN_SEPARATOR}a.y4m", folder.display());
        assert_eq!(key(doubled.into()), expected);
        // A path that names no file gives the error of canonicalize.
        let missing = file_key(
            &folder.join("b.y4m"),
            Err(io::ErrorKind::NotFound.into()),
            || false,
        );
        assert!(missing.is_err_and(|error| error.kind() == io::ErrorKind::NotFound));
        // A canonical path is the key.
        let canonical = folder.join("c.y4m");
        assert_eq!(
            file_key(&folder.join("link"), Ok(canonical.clone()), || true).ok(),
            Some(canonical)
        );
        Ok(())
    }

    #[test]
    fn a_verbatim_path_becomes_plain_when_it_names_the_same_file() {
        let plain = |verbatim| plain_windows_path(verbatim);
        assert_eq!(
            plain(r"\\?\C:\media\a.y4m").as_deref(),
            Some(r"C:\media\a.y4m")
        );
        assert_eq!(plain(r"\\?\d:\").as_deref(), Some(r"d:\"));
        assert_eq!(
            plain(r"\\?\UNC\server\share\a.ivf").as_deref(),
            Some(r"\\server\share\a.ivf")
        );
        assert_eq!(
            plain(r"\\?\C:\x\com10.y4m").as_deref(),
            Some(r"C:\x\com10.y4m")
        );
        assert_eq!(
            plain(r"\\?\C:\x\console.y4m").as_deref(),
            Some(r"C:\x\console.y4m")
        );
    }

    #[test]
    fn a_verbatim_path_stays_verbatim_when_the_plain_form_names_another_file() {
        for verbatim in [
            // Windows removes a trailing dot or space of a plain component.
            r"\\?\C:\media\a.",
            r"\\?\C:\media\a ",
            r"\\?\C:\dir.\a.y4m",
            // A reserved name is a device in a plain path.
            r"\\?\C:\media\NUL",
            r"\\?\C:\media\con.y4m",
            r"\\?\C:\media\Com1 .txt",
            r"\\?\C:\media\lpt9",
            "\\\\?\\C:\\media\\COM\u{b9}",
            r"\\?\C:\media\CONIN$",
            // A plain path splits at `/` and does not keep `.` or `..`.
            r"\\?\C:\a/b",
            r"\\?\C:\a\..\b",
            r"\\?\C:\a\.\b",
            r"\\?\C:\a\\b",
            r"\\?\UNC\server\\a",
            // Not a drive or a UNC share.
            r"\\?\Volume{0}\a",
            r"\\?\C:",
            r"C:\media\a.y4m",
            r"\\server\share\a",
        ] {
            assert_eq!(plain_windows_path(verbatim), None, "{verbatim}");
        }
        // MAX_PATH: 259 units are plain, more stay verbatim.
        let name = |units: usize| format!(r"\\?\C:\{}", "a".repeat(units - 3));
        assert!(plain_windows_path(&name(259)).is_some());
        assert_eq!(plain_windows_path(&name(260)), None);
    }

    #[cfg(windows)]
    #[test]
    fn canonical_paths_on_windows_are_plain_when_that_is_lossless() {
        use std::path::{Path, PathBuf};

        let plain = |path: &str| super::plain(PathBuf::from(path));
        assert_eq!(plain(r"\\?\C:\media\a.y4m"), Path::new(r"C:\media\a.y4m"));
        assert_eq!(
            plain(r"\\?\UNC\server\share\a"),
            Path::new(r"\\server\share\a")
        );
        assert_eq!(plain(r"\\?\C:\media\a."), Path::new(r"\\?\C:\media\a."));
        assert_eq!(plain(r"C:\media\a.y4m"), Path::new(r"C:\media\a.y4m"));
    }
}
