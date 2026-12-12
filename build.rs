//! Embeds `assets/XboxQuickOff.manifest` into the executable without any extra crates or tools.
//!
//! - MSVC: lets link.exe embed the manifest (`/MANIFEST:EMBED /MANIFESTINPUT:`).
//! - GNU (MinGW): writes a tiny COFF object holding an RT_MANIFEST resource in a `.rsrc`
//!   section and links it in (no windres needed).

use std::env;
use std::fs;
use std::path::PathBuf;

const MANIFEST: &str = "assets/XboxQuickOff.manifest";

fn main() {
    println!("cargo:rerun-if-changed={MANIFEST}");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let manifest_path = manifest_dir.join(MANIFEST);

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
        return;
    }

    let data = fs::read(&manifest_path).expect("read manifest");
    let machine: u16 = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => 0x014c,
        Ok("aarch64") => 0xaa64,
        _ => 0x8664,
    };
    let obj = build_manifest_coff(machine, &data);
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("xbox_quick_off_manifest.o");
    fs::write(&out, obj).expect("write manifest object");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

fn push_u16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn push_u32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// IMAGE_RESOURCE_DIRECTORY with a single ID entry.
fn push_dir(v: &mut Vec<u8>, id: u32, target: u32, is_subdir: bool) {
    push_u32(v, 0); // Characteristics
    push_u32(v, 0); // TimeDateStamp
    push_u16(v, 0); // MajorVersion
    push_u16(v, 0); // MinorVersion
    push_u16(v, 0); // NumberOfNamedEntries
    push_u16(v, 1); // NumberOfIdEntries
    push_u32(v, id);
    push_u32(v, if is_subdir { target | 0x8000_0000 } else { target });
}

fn build_manifest_coff(machine: u16, data: &[u8]) -> Vec<u8> {
    const RT_MANIFEST: u32 = 24;
    const CREATEPROCESS_MANIFEST_RESOURCE_ID: u32 = 1;
    const LANG_EN_US: u32 = 0x0409;

    // --- .rsrc section contents ---
    // [0]  type dir  (24) -> [24]
    // [24] name dir  (1)  -> [48]
    // [48] lang dir  (0x409) -> data entry [72]
    // [72] IMAGE_RESOURCE_DATA_ENTRY (16 bytes)
    // [88] manifest bytes
    let mut sec = Vec::new();
    push_dir(&mut sec, RT_MANIFEST, 24, true);
    push_dir(&mut sec, CREATEPROCESS_MANIFEST_RESOURCE_ID, 48, true);
    push_dir(&mut sec, LANG_EN_US, 72, false);
    let data_rva_field = sec.len() as u32; // relocated with ADDR32NB
    push_u32(&mut sec, 88); // OffsetToData (section-relative, fixed up to an RVA by the linker)
    push_u32(&mut sec, data.len() as u32);
    push_u32(&mut sec, 0); // CodePage
    push_u32(&mut sec, 0); // Reserved
    sec.extend_from_slice(data);
    while sec.len() % 8 != 0 {
        sec.push(0);
    }

    // IMAGE_REL_*_ADDR32NB
    let reloc_type: u16 = match machine {
        0x014c => 0x0007, // IMAGE_REL_I386_DIR32NB
        0xaa64 => 0x0002, // IMAGE_REL_ARM64_ADDR32NB
        _ => 0x0003,      // IMAGE_REL_AMD64_ADDR32NB
    };

    let header_len = 20 + 40;
    let raw_ptr = header_len as u32;
    let reloc_ptr = raw_ptr + sec.len() as u32;
    let symtab_ptr = reloc_ptr + 10;

    let mut obj = Vec::new();
    // IMAGE_FILE_HEADER
    push_u16(&mut obj, machine);
    push_u16(&mut obj, 1); // NumberOfSections
    push_u32(&mut obj, 0); // TimeDateStamp
    push_u32(&mut obj, symtab_ptr);
    push_u32(&mut obj, 1); // NumberOfSymbols
    push_u16(&mut obj, 0); // SizeOfOptionalHeader
    push_u16(&mut obj, 0); // Characteristics

    // IMAGE_SECTION_HEADER ".rsrc"
    obj.extend_from_slice(b".rsrc\0\0\0");
    push_u32(&mut obj, 0); // VirtualSize
    push_u32(&mut obj, 0); // VirtualAddress
    push_u32(&mut obj, sec.len() as u32);
    push_u32(&mut obj, raw_ptr);
    push_u32(&mut obj, reloc_ptr);
    push_u32(&mut obj, 0); // PointerToLinenumbers
    push_u16(&mut obj, 1); // NumberOfRelocations
    push_u16(&mut obj, 0); // NumberOfLinenumbers
    // INITIALIZED_DATA | ALIGN_4BYTES | MEM_READ
    push_u32(&mut obj, 0x0000_0040 | 0x0030_0000 | 0x4000_0000);

    obj.extend_from_slice(&sec);

    // IMAGE_RELOCATION
    push_u32(&mut obj, data_rva_field);
    push_u32(&mut obj, 0); // symbol index 0 = .rsrc section symbol
    push_u16(&mut obj, reloc_type);

    // IMAGE_SYMBOL ".rsrc" (static, section 1)
    obj.extend_from_slice(b".rsrc\0\0\0");
    push_u32(&mut obj, 0); // Value
    push_u16(&mut obj, 1); // SectionNumber
    push_u16(&mut obj, 0); // Type
    obj.push(3); // IMAGE_SYM_CLASS_STATIC
    obj.push(0); // NumberOfAuxSymbols

    // Empty string table
    push_u32(&mut obj, 4);
    obj
}
