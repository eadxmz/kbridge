use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn emit_msvc_resources(manifest_path: Option<PathBuf>, test_as_invoker: bool) {
    if Path::new("assets/kbridge.ico").exists() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/kbridge.ico");
        res.set("ProductName", "KBridge Graphics Suite");
        res.set(
            "FileDescription",
            "KBridge v2.0 — Driver Patcher, Anti-Stutter Daemon, ZeroLag-X Frame Gen & RTSS Overlay",
        );
        res.set("FileVersion", "2.0.0.0");
        res.set("ProductVersion", "2.0.0.0");
        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource compile warning: {}", e);
        }
    }

    if let Some(path) = manifest_path {
        let level = if test_as_invoker { "asInvoker" } else { "requireAdministrator" };
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", path.display());
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='{}'", level);
    }
}

/// Parses a .ico file and produces individual RT_ICON payloads plus the RT_GROUP_ICON header.
fn parse_ico(ico_bytes: &[u8]) -> Option<(Vec<(u16, Vec<u8>)>, Vec<u8>)> {
    if ico_bytes.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([ico_bytes[4], ico_bytes[5]]) as usize;
    if count == 0 || ico_bytes.len() < 6 + count * 16 {
        return None;
    }

    let mut icons = Vec::with_capacity(count);
    let mut grp = Vec::with_capacity(6 + count * 14);
    grp.extend_from_slice(&ico_bytes[0..6]); // idReserved, idType, idCount

    for idx in 0..count {
        let entry = &ico_bytes[6 + idx * 16..6 + (idx + 1) * 16];
        let size_in_res = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        if offset + size_in_res > ico_bytes.len() {
            return None;
        }
        let icon_id = (idx + 1) as u16;
        icons.push((icon_id, ico_bytes[offset..offset + size_in_res].to_vec()));
        // GRPICONDIRENTRY is first 12 bytes of ICONDIRENTRY + u16 nID
        grp.extend_from_slice(&entry[0..12]);
        grp.extend_from_slice(&icon_id.to_le_bytes());
    }

    Some((icons, grp))
}

/// Generates an x86_64 COFF `.o` containing a `.rsrc` section with RT_ICON (3),
/// RT_GROUP_ICON (14), and RT_MANIFEST (24) so MinGW GNU links resources without windres.
fn write_gnu_coff_rsrc(out_obj: &Path, ico_bytes: &[u8], manifest_bytes: &[u8]) -> Result<(), String> {
    let (icons, group_icon) = parse_ico(ico_bytes).ok_or_else(|| "Invalid kbridge.ico".to_string())?;

    // Collect leaf resources sorted by (type_id, name_id):
    // Type 3 = RT_ICON, Type 14 = RT_GROUP_ICON, Type 24 = RT_MANIFEST
    let mut types: Vec<(u32, Vec<(u32, Vec<u8>)>)> = Vec::new();
    let mut icon_entries = Vec::new();
    for (id, data) in icons {
        icon_entries.push((id as u32, data));
    }
    types.push((3, icon_entries));
    types.push((14, vec![(1, group_icon)]));
    types.push((24, vec![(1, manifest_bytes.to_vec())]));

    let num_types = types.len();
    let total_leaves: usize = types.iter().map(|(_, items)| items.len()).sum();

    // Calculate layout offsets inside .rsrc:
    // 1. Root Directory: 16 + num_types * 8
    // 2. Type Directories: sum(16 + items.len() * 8)
    // 3. Language Directories: total_leaves * (16 + 1 * 8)
    // 4. Data Entries: total_leaves * 16
    // 5. Data Payloads (4-byte aligned)
    let root_dir_size = 16 + num_types * 8;
    let type_dirs_offset = root_dir_size;
    let type_dirs_size: usize = types.iter().map(|(_, items)| 16 + items.len() * 8).sum();
    let lang_dirs_offset = type_dirs_offset + type_dirs_size;
    let lang_dirs_size = total_leaves * 24;
    let data_entries_offset = lang_dirs_offset + lang_dirs_size;
    let data_entries_size = total_leaves * 16;
    let payload_base = (data_entries_offset + data_entries_size + 3) & !3;

    let mut rsrc = vec![0u8; payload_base];

    let write_dir = |buf: &mut [u8], off: usize, entries: &[(u32, u32)]| {
        // IMAGE_RESOURCE_DIRECTORY (16 bytes): Characteristics=0, TimeDateStamp=0, Ver=0, NumNamed=0, NumId=len
        buf[off + 14..off + 16].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        for (i, (id, sub_off)) in entries.iter().enumerate() {
            let e = off + 16 + i * 8;
            buf[e..e + 4].copy_from_slice(&id.to_le_bytes());
            buf[e + 4..e + 8].copy_from_slice(&sub_off.to_le_bytes());
        }
    };

    let mut root_entries = Vec::with_capacity(num_types);
    let mut cur_type_dir = type_dirs_offset;
    let mut cur_lang_dir = lang_dirs_offset;
    let mut cur_data_entry = data_entries_offset;
    let mut relocations: Vec<(u32, u32)> = Vec::with_capacity(total_leaves); // (reloc_rsrc_offset, sym_idx)
    let mut symbol_offsets: Vec<u32> = Vec::with_capacity(total_leaves);

    for (type_id, items) in &types {
        root_entries.push((*type_id, 0x8000_0000 | (cur_type_dir as u32)));
        let mut name_entries = Vec::with_capacity(items.len());

        for (name_id, payload) in items {
            name_entries.push((*name_id, 0x8000_0000 | (cur_lang_dir as u32)));
            // Language directory (0x0409 = US English) -> points directly to IMAGE_RESOURCE_DATA_ENTRY (no high bit)
            write_dir(&mut rsrc, cur_lang_dir, &[(0x0409, cur_data_entry as u32)]);
            cur_lang_dir += 24;

            // Align payload to 4 bytes
            while rsrc.len() % 4 != 0 {
                rsrc.push(0);
            }
            let data_off = rsrc.len() as u32;
            rsrc.extend_from_slice(payload);

            // IMAGE_RESOURCE_DATA_ENTRY: OffsetToData (relocated), Size, CodePage=0, Reserved=0
            rsrc[cur_data_entry..cur_data_entry + 4].copy_from_slice(&0u32.to_le_bytes());
            rsrc[cur_data_entry + 4..cur_data_entry + 8]
                .copy_from_slice(&(payload.len() as u32).to_le_bytes());

            let sym_idx = symbol_offsets.len() as u32;
            symbol_offsets.push(data_off);
            relocations.push((cur_data_entry as u32, sym_idx));
            cur_data_entry += 16;
        }

        write_dir(&mut rsrc, cur_type_dir, &name_entries);
        cur_type_dir += 16 + items.len() * 8;
    }

    write_dir(&mut rsrc, 0, &root_entries);
    while rsrc.len() % 4 != 0 {
        rsrc.push(0);
    }

    // Build COFF x86_64 object file
    let coff_header_size = 20usize;
    let sec_header_size = 40usize;
    let raw_data_ptr = coff_header_size + sec_header_size;
    let reloc_ptr = raw_data_ptr + rsrc.len();
    let reloc_size = relocations.len() * 10;
    let symtab_ptr = reloc_ptr + reloc_size;

    let mut obj = Vec::with_capacity(symtab_ptr + symbol_offsets.len() * 18 + 256);

    // IMAGE_FILE_HEADER
    obj.extend_from_slice(&0x8664u16.to_le_bytes()); // Machine = AMD64
    obj.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    obj.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    obj.extend_from_slice(&(symtab_ptr as u32).to_le_bytes()); // PointerToSymbolTable
    obj.extend_from_slice(&(symbol_offsets.len() as u32).to_le_bytes()); // NumberOfSymbols
    obj.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader
    obj.extend_from_slice(&0u16.to_le_bytes()); // Characteristics

    // IMAGE_SECTION_HEADER (.rsrc)
    obj.extend_from_slice(b".rsrc\0\0\0");
    obj.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    obj.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    obj.extend_from_slice(&(rsrc.len() as u32).to_le_bytes()); // SizeOfRawData
    obj.extend_from_slice(&(raw_data_ptr as u32).to_le_bytes()); // PointerToRawData
    obj.extend_from_slice(&(reloc_ptr as u32).to_le_bytes()); // PointerToRelocations
    obj.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    obj.extend_from_slice(&(relocations.len() as u16).to_le_bytes()); // NumberOfRelocations
    obj.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    obj.extend_from_slice(&0x4000_0040u32.to_le_bytes()); // CNT_INITIALIZED_DATA | MEM_READ

    // Section raw data
    obj.extend_from_slice(&rsrc);

    // Relocations (IMAGE_REL_AMD64_ADDR32NB = 0x0003)
    for (va, sym_idx) in &relocations {
        obj.extend_from_slice(&va.to_le_bytes());
        obj.extend_from_slice(&sym_idx.to_le_bytes());
        obj.extend_from_slice(&3u16.to_le_bytes());
    }

    // Symbol table + String table
    let mut strtab: Vec<u8> = vec![0, 0, 0, 0];
    for (idx, off) in symbol_offsets.iter().enumerate() {
        let sym_name = format!("__kbridge_rsrc_{}", idx);
        let str_off = strtab.len() as u32;
        strtab.extend_from_slice(sym_name.as_bytes());
        strtab.push(0);

        obj.extend_from_slice(&0u32.to_le_bytes()); // Zeroes -> long name in string table
        obj.extend_from_slice(&str_off.to_le_bytes());
        obj.extend_from_slice(&off.to_le_bytes()); // Value (offset in section 1)
        obj.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber = 1 (.rsrc)
        obj.extend_from_slice(&0u16.to_le_bytes()); // Type
        obj.push(3); // IMAGE_SYM_CLASS_STATIC
        obj.push(0); // NumberOfAuxSymbols
    }
    let strtab_len = strtab.len() as u32;
    strtab[0..4].copy_from_slice(&strtab_len.to_le_bytes());
    obj.extend_from_slice(&strtab);

    fs::write(out_obj, &obj).map_err(|e| format!("Failed writing COFF rsrc: {}", e))
}

fn main() {
    let target = env::var("TARGET").unwrap_or_default();
    let test_as_invoker = env::var("KBRIDGE_TEST_AS_INVOKER").as_deref() == Ok("1");
    let raw_manifest = fs::read_to_string("app.manifest").unwrap_or_default();
    let effective_manifest = if test_as_invoker {
        raw_manifest.replace("requireAdministrator", "asInvoker")
    } else {
        raw_manifest
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap_or_else(|_| ".".to_string()));
    let manifest_out = out_dir.join("effective.manifest");
    let _ = fs::write(&manifest_out, effective_manifest.as_bytes());
    let manifest_path = manifest_out.canonicalize().ok().or_else(|| Path::new("app.manifest").canonicalize().ok());

    if target.contains("msvc") {
        emit_msvc_resources(manifest_path, test_as_invoker);
    } else if target.contains("gnu") {
        let ico_bytes = fs::read("assets/kbridge.ico").unwrap_or_default();
        if !ico_bytes.is_empty() && !effective_manifest.is_empty() {
            let obj_path = out_dir.join("kbridge_rsrc.o");
            match write_gnu_coff_rsrc(&obj_path, &ico_bytes, effective_manifest.as_bytes()) {
                Ok(()) => {
                    println!("cargo:rustc-link-arg-bins={}", obj_path.display());
                }
                Err(e) => {
                    println!("cargo:warning=Skipping GNU COFF resource embed: {}", e);
                }
            }
        }
    }

    println!("cargo:rerun-if-env-changed=KBRIDGE_TEST_AS_INVOKER");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/kbridge.ico");
    println!("cargo:rerun-if-changed=assets/icon_64.rgba");
    println!("cargo:rerun-if-changed=assets/icon_32.rgba");
    println!("cargo:rerun-if-changed=build.rs");
}
