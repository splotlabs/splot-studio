// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! What a shipped executable needs from the machine it runs on.
//!
//! Each OS's own tool lists the libraries an executable loads at start:
//! `objdump -p` and `ldd` on Linux, `otool -L`/`otool -l` on macOS,
//! `dumpbin /dependents` on Windows. Anything outside the operating system's
//! own libraries fails: a package must not depend on a developer's machine.

use std::path::Path;
use std::process::Command;

use crate::package::Os;

/// Libraries every Linux distribution this package targets provides with
/// glibc itself, plus the compiler runtime.
const LINUX_SYSTEM: [&str; 7] = [
    "libc.so.6",
    "libm.so.6",
    "libgcc_s.so.1",
    "ld-linux-x86-64.so.2",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
];

/// Windows system DLLs (all in `System32` on Windows 10 and 11). The C
/// runtime is linked statically (`+crt-static`), so `vcruntime*.dll` and
/// `msvcp*.dll` are deliberately absent: they are not on a clean machine.
const WINDOWS_SYSTEM: [&str; 48] = [
    "kernel32.dll",
    "kernelbase.dll",
    "ntdll.dll",
    "user32.dll",
    "gdi32.dll",
    "advapi32.dll",
    "shell32.dll",
    "shcore.dll",
    "ole32.dll",
    "oleaut32.dll",
    "comctl32.dll",
    "comdlg32.dll",
    "uxtheme.dll",
    "dwmapi.dll",
    "imm32.dll",
    "opengl32.dll",
    "ws2_32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "userenv.dll",
    "shlwapi.dll",
    "uiautomationcore.dll",
    "propsys.dll",
    "winmm.dll",
    "version.dll",
    "secur32.dll",
    "crypt32.dll",
    "ncrypt.dll",
    "msvcrt.dll",
    "ucrtbase.dll",
    "dxgi.dll",
    "d3d11.dll",
    "d3d12.dll",
    "setupapi.dll",
    "cfgmgr32.dll",
    "powrprof.dll",
    "hid.dll",
    "dbghelp.dll",
    "synchronization.dll",
    "msimg32.dll",
    "psapi.dll",
    "winspool.drv",
    "combase.dll",
    "dwrite.dll",
    "d2d1.dll",
    "dcomp.dll",
    "usp10.dll",
    "rpcrt4.dll",
];

/// What the tools said about one executable.
#[derive(Debug, Default)]
pub struct Linked {
    /// The libraries it loads at start, as the tool names them.
    pub libraries: Vec<String>,
    /// Linux: the newest `GLIBC_x.y` symbol version it requires.
    pub glibc: Option<String>,
    /// macOS: the newest `minos` among its load commands.
    pub minos: Option<String>,
}

/// Lists and checks the start-up libraries of `exe`. `extra` are further
/// library names this one executable may need (the GUI needs fontconfig on
/// Linux).
pub fn linked(os: Os, exe: &Path, extra: &[&str]) -> Result<Linked, String> {
    match os {
        Os::Linux => linux(exe, extra),
        Os::Macos => macos(exe),
        Os::Windows => windows(exe),
    }
}

fn tool(program: &str, args: &[&str], exe: &Path) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .arg(exe)
        // No inherited library path may hide a missing library.
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("DYLD_LIBRARY_PATH")
        .env_remove("DYLD_FALLBACK_LIBRARY_PATH")
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        Ok(text)
    } else {
        Err(format!(
            "{program} {} {} exited with {}: {}{}",
            args.join(" "),
            exe.display(),
            output.status,
            text.trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn linux(exe: &Path, extra: &[&str]) -> Result<Linked, String> {
    let dump = tool("objdump", &["-p"], exe)?;
    let mut linked = Linked::default();
    let mut problems = Vec::new();
    let mut newest: Option<(u32, u32, u32)> = None;
    for line in dump.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["NEEDED", name] => {
                if !LINUX_SYSTEM.contains(name) && !extra.contains(name) {
                    problems.push(format!(
                        "needs {name}, which is not an expected system library"
                    ));
                }
                linked.libraries.push((*name).to_owned());
            }
            ["RPATH" | "RUNPATH", path] if !path.starts_with("$ORIGIN") => {
                problems.push(format!("searches {path} for libraries"));
            }
            // `hash flags index GLIBC_x.y` under "Version References". A weak
            // reference (flag 0x2) only warns when missing: std looks those
            // functions up and falls back, so they set no floor.
            [_, flags, _, version] if version.starts_with("GLIBC_") => {
                let weak = u32::from_str_radix(flags.trim_start_matches("0x"), 16)
                    .is_ok_and(|f| f & 0x2 != 0);
                if let (false, Some(parsed)) = (weak, glibc_version(version)) {
                    newest = newest.max(Some(parsed));
                }
            }
            _ => {}
        }
    }
    linked.glibc = newest.map(|(a, b, c)| {
        if c == 0 {
            format!("{a}.{b}")
        } else {
            format!("{a}.{b}.{c}")
        }
    });
    if !linked.libraries.is_empty() {
        // `ldd` resolves the whole tree; "not found" anywhere is fatal.
        let resolved = tool("ldd", &[], exe)?;
        for line in resolved.lines().filter(|l| l.contains("not found")) {
            problems.push(format!("cannot load {}", line.trim()));
        }
    }
    verdict(exe, linked, &problems)
}

/// `GLIBC_2.34` as (2, 34, 0); `GLIBC_PRIVATE` is not a version.
fn glibc_version(word: &str) -> Option<(u32, u32, u32)> {
    let mut parts = word.strip_prefix("GLIBC_")?.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    Some((major, minor, patch))
}

fn macos(exe: &Path) -> Result<Linked, String> {
    let mut linked = Linked::default();
    let mut problems = Vec::new();
    // The first line names the file itself.
    for line in tool("otool", &["-L"], exe)?.lines().skip(1) {
        let path = line
            .trim()
            .split(" (compatibility")
            .next()
            .unwrap_or_default();
        if path.is_empty() {
            continue;
        }
        if !(path.starts_with("/usr/lib/") || path.starts_with("/System/Library/")) {
            problems.push(format!("loads {path}, which is not part of macOS"));
        }
        linked.libraries.push(path.to_owned());
    }
    let commands = tool("otool", &["-l"], exe)?;
    let mut newest: Option<(u32, u32)> = None;
    for line in commands.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["path", path, ..]
                if !(path.starts_with("@executable_path") || path.starts_with("@loader_path")) =>
            {
                problems.push(format!("has the run path {path}"));
            }
            ["minos", version] => {
                let mut parts = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
                let parsed = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
                newest = newest.max(Some(parsed));
            }
            _ => {}
        }
    }
    linked.minos = newest.map(|(major, minor)| format!("{major}.{minor}"));
    verdict(exe, linked, &problems)
}

fn windows(exe: &Path) -> Result<Linked, String> {
    let dumpbin = dumpbin()?;
    let text = tool(&dumpbin, &["/nologo", "/dependents"], exe)?;
    let mut linked = Linked::default();
    let mut problems = Vec::new();
    for line in text.lines() {
        let name = line.trim().to_ascii_lowercase();
        // `name` is already lowercase.
        let is_library = Path::new(&name)
            .extension()
            .is_some_and(|e| e == "dll" || e == "drv");
        if !is_library || name.contains(' ') {
            continue;
        }
        let system = name.starts_with("api-ms-win-")
            || name.starts_with("ext-ms-win-")
            || WINDOWS_SYSTEM.contains(&name.as_str());
        if !system {
            problems.push(format!("loads {name}, which is not a Windows system DLL"));
        }
        linked.libraries.push(name);
    }
    if linked.libraries.is_empty() {
        problems.push("dumpbin listed no DLL at all; its output was not understood".to_owned());
    }
    verdict(exe, linked, &problems)
}

/// `dumpbin.exe` from the newest Visual Studio with the C++ tools, found
/// with `vswhere`, which every Visual Studio installation provides.
fn dumpbin() -> Result<String, String> {
    let base = std::env::var("ProgramFiles(x86)")
        .map_err(|_| "ProgramFiles(x86) is not set".to_owned())?;
    let vswhere = Path::new(&base).join("Microsoft Visual Studio/Installer/vswhere.exe");
    let output = Command::new(&vswhere)
        .args(["-latest", "-products", "*", "-find"])
        .arg("VC\\Tools\\MSVC\\**\\bin\\Hostx64\\x64\\dumpbin.exe")
        .output()
        .map_err(|e| format!("cannot run {}: {e}", vswhere.display()))?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "vswhere found no dumpbin.exe (Visual Studio C++ tools)".to_owned())
}

fn verdict(exe: &Path, linked: Linked, problems: &[String]) -> Result<Linked, String> {
    if problems.is_empty() {
        Ok(linked)
    } else {
        Err(format!("{}: {}", exe.display(), problems.join("; ")))
    }
}

/// The PE optional header's `Subsystem`: 2 is a window program, 3 a console
/// program. `None` when `bytes` is not a PE image.
pub fn pe_subsystem(bytes: &[u8]) -> Option<u16> {
    let at = |offset: usize, len: usize| bytes.get(offset..offset + len);
    if at(0, 2)? != b"MZ" {
        return None;
    }
    let pe = u32::from_le_bytes(at(0x3c, 4)?.try_into().ok()?) as usize;
    if at(pe, 4)? != b"PE\0\0" {
        return None;
    }
    // Signature (4) + COFF header (20); Subsystem sits at the same offset (68)
    // in PE32 and PE32+ optional headers.
    let optional = pe + 24;
    let magic = u16::from_le_bytes(at(optional, 2)?.try_into().ok()?);
    if magic != 0x10b && magic != 0x20b {
        return None;
    }
    Some(u16::from_le_bytes(at(optional + 68, 2)?.try_into().ok()?))
}

/// Whether a PE image's `.rsrc` root directory contains both `RT_ICON` (3) and
/// `RT_GROUP_ICON` (14) entries. Returns `false` for non-PE or truncated bytes.
#[must_use]
pub fn pe_has_icon(bytes: &[u8]) -> bool {
    pe_has_icon_inner(bytes).unwrap_or(false)
}

fn pe_has_icon_inner(bytes: &[u8]) -> Option<bool> {
    let read_u16 = |offset: usize| -> Option<u16> {
        Some(u16::from_le_bytes(
            bytes.get(offset..offset + 2)?.try_into().ok()?,
        ))
    };
    let read_u32 = |offset: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            bytes.get(offset..offset + 4)?.try_into().ok()?,
        ))
    };
    if bytes.get(0..2)? != b"MZ" {
        return Some(false);
    }
    let pe = usize::try_from(read_u32(0x3c)?).ok()?;
    if bytes.get(pe..pe + 4)? != b"PE\0\0" {
        return Some(false);
    }
    let sections = usize::from(read_u16(pe + 6)?);
    let optional_size = usize::from(read_u16(pe + 20)?);
    let optional = pe.checked_add(24)?;
    let magic = read_u16(optional)?;
    // Resource Table is DataDirectory[2]: offset 96 in PE32, 112 in PE32+.
    let (count_offset, dir_offset) = match magic {
        0x10b => (92usize, 96usize),
        0x20b => (108usize, 112usize),
        _ => return Some(false),
    };
    if optional_size < dir_offset + 24 {
        return Some(false);
    }
    if read_u32(optional.checked_add(count_offset)?)? < 3 {
        return Some(false);
    }
    let rsrc_entry = optional.checked_add(dir_offset + 16)?;
    let rsrc_rva = read_u32(rsrc_entry)?;
    let rsrc_size = read_u32(rsrc_entry + 4)?;
    if rsrc_rva == 0 || rsrc_size < 16 {
        return Some(false);
    }

    let section_table = optional.checked_add(optional_size)?;
    let mut root_offset = None;
    for index in 0..sections {
        let header = section_table.checked_add(index.checked_mul(40)?)?;
        let virtual_size = read_u32(header + 8)?;
        let virtual_addr = read_u32(header + 12)?;
        let raw_size = read_u32(header + 16)?;
        let raw_ptr = read_u32(header + 20)?;
        let span = virtual_size.max(raw_size);
        let end = virtual_addr.checked_add(span)?;
        if rsrc_rva >= virtual_addr && rsrc_rva < end {
            let delta = rsrc_rva - virtual_addr;
            if delta < raw_size {
                root_offset = usize::try_from(raw_ptr.checked_add(delta)?).ok();
                break;
            }
        }
    }
    let root = root_offset?;
    let named = usize::from(read_u16(root + 12)?);
    let by_id = usize::from(read_u16(root + 14)?);
    let total = named.checked_add(by_id)?;
    let entries_start = root.checked_add(16)?;
    let mut has_icon = false;
    let mut has_group = false;
    for index in 0..total {
        let entry = entries_start.checked_add(index.checked_mul(8)?)?;
        let name_or_id = read_u32(entry)?;
        // High bit clear indicates an integer resource type ID.
        if name_or_id & 0x8000_0000 == 0 {
            if name_or_id == 3 {
                has_icon = true;
            } else if name_or_id == 14 {
                has_group = true;
            }
        }
    }
    Some(has_icon && has_group)
}

/// The `<string>` value immediately following `<key>{key}</key>` in a macOS
/// XML property list, if present.
#[must_use]
pub fn plist_string<'a>(plist: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("<key>{key}</key>");
    let rest = plist.split_once(&needle)?.1.trim_start();
    let after_open = rest.strip_prefix("<string>")?;
    let (value, _) = after_open.split_once("</string>")?;
    Some(value)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::run::root;

    use super::*;

    #[test]
    fn glibc_versions_order_numerically() {
        assert_eq!(glibc_version("GLIBC_2.34"), Some((2, 34, 0)));
        assert_eq!(glibc_version("GLIBC_2.2.5"), Some((2, 2, 5)));
        assert_eq!(glibc_version("GLIBC_PRIVATE"), None);
        assert!(glibc_version("GLIBC_2.9") < glibc_version("GLIBC_2.10"));
    }

    #[test]
    fn pe_subsystem_is_read_from_the_optional_header() {
        let mut image = vec![0_u8; 0x200];
        image[..2].copy_from_slice(b"MZ");
        image[0x3c..0x40].copy_from_slice(&0x80_u32.to_le_bytes());
        image[0x80..0x84].copy_from_slice(b"PE\0\0");
        image[0x98..0x9a].copy_from_slice(&0x20b_u16.to_le_bytes());
        image[0x98 + 68..0x98 + 70].copy_from_slice(&2_u16.to_le_bytes());
        assert_eq!(pe_subsystem(&image), Some(2));
        image[0x98..0x9a].copy_from_slice(&0x999_u16.to_le_bytes());
        assert_eq!(pe_subsystem(&image), None);
        assert_eq!(pe_subsystem(b"\x7fELF"), None);
        assert_eq!(pe_subsystem(&image[..0x90]), None);
    }

    fn synthetic_pe_with_rsrc_types(type_ids: &[u32]) -> Vec<u8> {
        let mut image = vec![0_u8; 0x400];
        image[..2].copy_from_slice(b"MZ");
        image[0x3c..0x40].copy_from_slice(&0x80_u32.to_le_bytes());
        image[0x80..0x84].copy_from_slice(b"PE\0\0");
        // COFF header: 1 section, 0xf0-byte PE32+ optional header.
        image[0x86..0x88].copy_from_slice(&1_u16.to_le_bytes());
        image[0x94..0x96].copy_from_slice(&0xf0_u16.to_le_bytes());
        let opt = 0x98;
        image[opt..opt + 2].copy_from_slice(&0x20b_u16.to_le_bytes());
        image[opt + 108..opt + 112].copy_from_slice(&16_u32.to_le_bytes());
        // DataDirectory[2] (.rsrc): RVA 0x2000, size 0x100.
        image[opt + 112 + 16..opt + 112 + 20].copy_from_slice(&0x2000_u32.to_le_bytes());
        image[opt + 112 + 20..opt + 112 + 24].copy_from_slice(&0x100_u32.to_le_bytes());
        // Section header at opt + 0xf0 = 0x188: .rsrc mapped from RVA 0x2000 to raw 0x200.
        let sec = opt + 0xf0;
        image[sec..sec + 5].copy_from_slice(b".rsrc");
        image[sec + 8..sec + 12].copy_from_slice(&0x100_u32.to_le_bytes());
        image[sec + 12..sec + 16].copy_from_slice(&0x2000_u32.to_le_bytes());
        image[sec + 16..sec + 20].copy_from_slice(&0x100_u32.to_le_bytes());
        image[sec + 20..sec + 24].copy_from_slice(&0x200_u32.to_le_bytes());
        // IMAGE_RESOURCE_DIRECTORY at raw offset 0x200.
        let rsrc = 0x200;
        let id_count = u16::try_from(type_ids.len()).unwrap_or(0);
        image[rsrc + 14..rsrc + 16].copy_from_slice(&id_count.to_le_bytes());
        for (i, &id) in type_ids.iter().enumerate() {
            let entry = rsrc + 16 + i * 8;
            image[entry..entry + 4].copy_from_slice(&id.to_le_bytes());
            image[entry + 4..entry + 8].copy_from_slice(&0x8000_0040_u32.to_le_bytes());
        }
        image
    }

    #[test]
    fn pe_icon_resource_detection() {
        assert!(pe_has_icon(&synthetic_pe_with_rsrc_types(&[3, 14])));
        assert!(!pe_has_icon(&synthetic_pe_with_rsrc_types(&[3])));
        assert!(!pe_has_icon(&synthetic_pe_with_rsrc_types(&[14])));
        assert!(!pe_has_icon(&synthetic_pe_with_rsrc_types(&[])));
        assert!(!pe_has_icon(b"\x7fELF"));
        assert!(!pe_has_icon(&[]));
    }

    #[test]
    fn packaging_icon_assets_are_present_and_well_formed() {
        let root = root();

        let svg = fs::read_to_string(root.join("packaging/icons/splot-studio.svg"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(svg.contains("PolyForm-Noncommercial-1.0.0"));
        assert!(svg.contains("<path "));
        assert!(
            !svg.contains("<text"),
            "SVG icon must not depend on system fonts"
        );

        let png = fs::read(root.join("packaging/icons/splot-studio.png"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(
            u32::from_be_bytes([png[16], png[17], png[18], png[19]]),
            512
        );
        assert_eq!(
            u32::from_be_bytes([png[20], png[21], png[22], png[23]]),
            512
        );
        assert_eq!((png[24], png[25]), (8, 6), "PNG must be 8-bit RGBA");

        let icns = fs::read(root.join("packaging/macos/AppIcon.icns"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(icns.starts_with(b"icns"));
        let declared = u32::from_be_bytes([icns[4], icns[5], icns[6], icns[7]]) as usize;
        assert_eq!(declared, icns.len());
        let mut pos = 8;
        let mut types = Vec::new();
        while pos + 8 <= icns.len() {
            let tag = std::str::from_utf8(&icns[pos..pos + 4]).unwrap_or("");
            let len =
                u32::from_be_bytes([icns[pos + 4], icns[pos + 5], icns[pos + 6], icns[pos + 7]])
                    as usize;
            assert!(len >= 8 && pos + len <= icns.len());
            types.push(tag.to_owned());
            pos += len;
        }
        assert_eq!(pos, icns.len());
        assert!(
            types.iter().any(|t| t == "ic10"),
            "missing 1024px ic10 entry"
        );

        let ico = fs::read(root.join("packaging/windows/splot-studio.ico"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(u16::from_le_bytes([ico[0], ico[1]]), 0);
        assert_eq!(u16::from_le_bytes([ico[2], ico[3]]), 1);
        let count = usize::from(u16::from_le_bytes([ico[4], ico[5]]));
        assert_eq!(count, 7);
        let sizes: Vec<u16> = (0..count)
            .map(|i| {
                let w = u16::from(ico[6 + i * 16]);
                if w == 0 { 256 } else { w }
            })
            .collect();
        assert_eq!(sizes, [16, 24, 32, 48, 64, 128, 256]);

        let plist = crate::package::macos_plist().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(plist_string(&plist, "CFBundleIconFile"), Some("AppIcon"));
        assert_eq!(
            plist_string(&plist, "CFBundleIdentifier"),
            Some(crate::release::MACOS_BUNDLE_ID)
        );
        assert_eq!(
            plist_string(&plist, "CFBundleShortVersionString"),
            Some(crate::release::VERSION)
        );
        assert_eq!(
            plist_string(&plist, "CFBundleVersion"),
            Some(crate::release::VERSION)
        );

        let desktop =
            fs::read_to_string(root.join("packaging/linux/io.github.splotlabs.studio.desktop"))
                .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            desktop_entry_value(&desktop, "StartupWMClass"),
            Some("io.github.splotlabs.studio")
        );
        assert_eq!(
            desktop_entry_value(&desktop, "Icon"),
            Some("io.github.splotlabs.studio")
        );
        assert_eq!(
            desktop_entry_value(&desktop, "Exec"),
            Some("splot-studio %F")
        );
    }

    #[test]
    fn metadata_parsers_bind_values_to_their_keys() {
        let plist = "<dict>\n\t<key>CFBundleName</key>\n\t<string>AppIcon</string>\n\
                     \t<key>CFBundleIconFile</key>\n\t<string>Other</string>\n</dict>";
        assert_eq!(plist_string(plist, "CFBundleIconFile"), Some("Other"));
        assert_eq!(plist_string(plist, "CFBundleIdentifier"), None);

        let desktop = "# Icon=io.github.splotlabs.studio\n[Other]\nIcon=wrong\n\
                       [Desktop Entry]\nName=Splot Studio\nIcon=real-icon\n";
        assert_eq!(desktop_entry_value(desktop, "Icon"), Some("real-icon"));
        assert_eq!(desktop_entry_value(desktop, "StartupWMClass"), None);
    }

    fn desktop_entry_value<'a>(desktop: &'a str, key: &str) -> Option<&'a str> {
        let mut in_desktop_entry = false;
        for line in desktop.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                in_desktop_entry = line == "[Desktop Entry]";
                continue;
            }
            if in_desktop_entry
                && let Some((k, v)) = line.split_once('=')
                && k.trim() == key
            {
                return Some(v.trim());
            }
        }
        None
    }
}
