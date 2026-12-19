#![cfg(windows)]

use std::fs::File;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;

#[test]
fn windows_executable_uses_console_subsystem() -> std::io::Result<()> {
    // PowerShell chooses whether to wait using the PE subsystem, before main runs.
    let mut exe = File::open(env!("CARGO_BIN_EXE_teamy-transcriber"))?;
    let mut dos_header = [0; 64];
    exe.read_exact(&mut dos_header)?;
    assert_eq!(&dos_header[..2], b"MZ");
    let pe_offset = u32::from_le_bytes([
        dos_header[60],
        dos_header[61],
        dos_header[62],
        dos_header[63],
    ]);
    exe.seek(SeekFrom::Start(u64::from(pe_offset)))?;
    let mut pe_header = [0; 94];
    exe.read_exact(&mut pe_header)?;
    assert_eq!(&pe_header[..4], b"PE\0\0");
    let subsystem = u16::from_le_bytes([pe_header[92], pe_header[93]]);
    assert_eq!(subsystem, 3, "expected IMAGE_SUBSYSTEM_WINDOWS_CUI");
    Ok(())
}
