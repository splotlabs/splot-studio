// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compiles the `.slint` interface into Rust, embeds the Windows application
//! icon resource, and limits where Windows looks for imported DLLs.

use std::error::Error;
use std::path::PathBuf;
use std::{env, fs, io};

const WINDOW_ICON_PNG: &str = "../../packaging/icons/splot-studio.png";
const WINDOWS_ICON_ICO: &str = "../../packaging/windows/splot-studio.ico";

fn main() -> Result<(), Box<dyn Error>> {
    const ORIGIN: &str = "SPLOT_STUDIO_TEST_UPDATE_ORIGIN";
    const KEYS: &str = "SPLOT_STUDIO_TEST_UPDATE_KEYS";
    println!("cargo:rustc-check-cfg=cfg(studio_installed_update_test)");
    println!("cargo:rerun-if-env-changed={ORIGIN}");
    println!("cargo:rerun-if-env-changed={KEYS}");
    println!("cargo:rerun-if-env-changed=SPLOT_STUDIO_UPDATE_KEYS");
    match (env::var(ORIGIN), env::var(KEYS)) {
        (Ok(origin), Ok(keys))
            if origin
                .strip_prefix("http://127.0.0.1:")
                .and_then(|port| port.parse::<u16>().ok())
                .is_some_and(|port| port != 0)
                && PathBuf::from(&keys).is_absolute() =>
        {
            println!("cargo:rustc-cfg=studio_installed_update_test");
            println!("cargo:rerun-if-changed={keys}");
        }
        (Err(env::VarError::NotPresent), Err(env::VarError::NotPresent)) => {}
        _ => {
            return Err(
                io::Error::other("Supply a loopback test origin and absolute key path.").into(),
            );
        }
    }
    println!("cargo:rerun-if-changed={WINDOW_ICON_PNG}");
    println!("cargo:rerun-if-changed={WINDOWS_ICON_ICO}");

    let ico = fs::read(WINDOWS_ICON_ICO)
        .map_err(|e| io::Error::other(format!("cannot read {WINDOWS_ICON_ICO}: {e}")))?;
    let res = ico_to_res(&ico).map_err(io::Error::other)?;
    let out_dir = PathBuf::from(
        env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("OUT_DIR is not set"))?,
    );
    let res_path = out_dir.join("splot-studio-icon.res");
    fs::write(&res_path, res)
        .map_err(|e| io::Error::other(format!("cannot write {}: {e}", res_path.display())))?;

    // The imports resolve from System32 only, not from the folder of the
    // executable or the working directory (#29). `src/dll_search.rs` does
    // the same for DLLs loaded while the app runs.
    if env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        // A system DLL can have imports of its own. Load the graphics and
        // crypto modules only after main sets the process search policy.
        for dll in ["opengl32.dll", "dxgi.dll", "advapi32.dll", "bcrypt.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        // MSVC link.exe converts .res files to COFF resources via cvtres.
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
    }
    // "native" resolves per target without Qt: cupertino on macOS, fluent on
    // Windows and Linux. `SLINT_STYLE` and `SLINT_EMBED_RESOURCES` are
    // overridden so builds stay reproducible and always embed the window icon.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("native".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app-window.slint", config)?;
    Ok(())
}

/// Converts a Windows `.ico` file into a 32-bit binary `.res` file containing
/// one `RT_ICON` resource per frame and one `RT_GROUP_ICON` directory resource.
fn ico_to_res(ico: &[u8]) -> Result<Vec<u8>, String> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const ICON_FLAGS: u16 = 0x1010;
    const GROUP_FLAGS: u16 = 0x1030;
    const LANG_EN_US: u16 = 0x0409;

    if ico.len() < 6 {
        return Err("ICO file is shorter than the 6-byte header".into());
    }
    let reserved = read_u16(ico, 0)?;
    let kind = read_u16(ico, 2)?;
    let count = read_u16(ico, 4)?;
    if reserved != 0 || kind != 1 || count == 0 {
        return Err(format!(
            "invalid ICO header: reserved={reserved}, type={kind}, count={count}"
        ));
    }
    let count_usize = usize::from(count);
    let table_end = 6usize
        .checked_add(count_usize * 16)
        .ok_or_else(|| "ICO directory table overflows".to_owned())?;
    if table_end > ico.len() {
        return Err("ICO directory table extends past EOF".into());
    }

    let mut res = Vec::with_capacity(ico.len() + 64 * (count_usize + 2));
    // Every 32-bit .res file starts with a 32-byte null resource header.
    write_resource(&mut res, 0, 0, 0, 0, &[])?;

    let mut group = Vec::with_capacity(6 + count_usize * 14);
    group.extend_from_slice(&ico[..6]);

    for index in 0..count_usize {
        let entry_offset = 6 + index * 16;
        let entry = &ico[entry_offset..entry_offset + 16];
        let size = usize::try_from(read_u32(entry, 8)?)
            .map_err(|_| "ICO entry size does not fit in usize".to_owned())?;
        let offset = usize::try_from(read_u32(entry, 12)?)
            .map_err(|_| "ICO entry offset does not fit in usize".to_owned())?;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| format!("ICO entry {index} range overflows"))?;
        if size == 0 || end > ico.len() {
            return Err(format!(
                "ICO entry {index} range {offset}..{end} is out of bounds"
            ));
        }
        let icon_id = u16::try_from(index + 1)
            .map_err(|_| "ICO contains more than 65535 icons".to_owned())?;
        write_resource(
            &mut res,
            RT_ICON,
            icon_id,
            ICON_FLAGS,
            LANG_EN_US,
            &ico[offset..end],
        )?;
        group.extend_from_slice(&entry[..12]);
        group.extend_from_slice(&icon_id.to_le_bytes());
    }

    write_resource(&mut res, RT_GROUP_ICON, 1, GROUP_FLAGS, LANG_EN_US, &group)?;
    Ok(res)
}

/// Appends one ordinal-type, ordinal-name Win32 `RESOURCEHEADER` (32 bytes)
/// followed by `data` and 4-byte alignment padding.
fn write_resource(
    out: &mut Vec<u8>,
    type_id: u16,
    name_id: u16,
    flags: u16,
    language_id: u16,
    data: &[u8],
) -> Result<(), String> {
    let data_size =
        u32::try_from(data.len()).map_err(|_| "resource payload exceeds 4 GiB".to_owned())?;
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&32_u32.to_le_bytes());
    out.extend_from_slice(&0xffff_u16.to_le_bytes());
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xffff_u16.to_le_bytes());
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&language_id.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes()); // Version
    out.extend_from_slice(&0_u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    let pad = (4 - (data.len() % 4)) % 4;
    out.resize(out.len() + pad, 0);
    Ok(())
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| format!("unexpected EOF reading u16 at {offset}"))?;
    let array: [u8; 2] = slice
        .try_into()
        .map_err(|_| "invalid u16 slice length".to_owned())?;
    Ok(u16::from_le_bytes(array))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| format!("unexpected EOF reading u32 at {offset}"))?;
    let array: [u8; 4] = slice
        .try_into()
        .map_err(|_| "invalid u32 slice length".to_owned())?;
    Ok(u32::from_le_bytes(array))
}
