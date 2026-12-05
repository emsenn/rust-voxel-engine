//! Finding a mod's manifest inside its WebAssembly module.
//!
//! The manifest lives in a custom section (see [`rve_protocol::manifest`]),
//! so it can be read by walking the module's section headers. Nothing is
//! compiled or executed to learn who a mod is and what it asks for.

use rve_protocol::manifest::{Manifest, SECTION};

const HEADER: [u8; 8] = *b"\0asm\x01\0\0\0";
const CUSTOM: u8 = 0;

/// Reads and parses the manifest of a module.
pub fn read(wasm: &[u8]) -> Result<Manifest, String> {
    let text = section(wasm, SECTION)?.ok_or_else(|| format!("the module has no `{SECTION}` section"))?;
    let text = std::str::from_utf8(text).map_err(|_| "the manifest is not UTF-8".to_string())?;
    Manifest::parse(text).map_err(|error| format!("manifest: {error}"))
}

/// A module that consists of a manifest and nothing else. It has no code,
/// so only runtimes that ignore the module body (native mods in tests) can
/// instantiate it.
pub fn module_with_manifest(text: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    write_u32(&mut payload, SECTION.len() as u32);
    payload.extend_from_slice(SECTION.as_bytes());
    payload.extend_from_slice(text.as_bytes());
    let mut module = HEADER.to_vec();
    module.push(CUSTOM);
    write_u32(&mut module, payload.len() as u32);
    module.extend(payload);
    module
}

/// The contents of the first custom section called `name`.
fn section<'a>(wasm: &'a [u8], name: &str) -> Result<Option<&'a [u8]>, String> {
    let malformed = || "not a WebAssembly module".to_string();
    let mut rest = wasm.strip_prefix(&HEADER).ok_or_else(malformed)?;
    while let [id, after @ ..] = rest {
        let (size, after) = read_u32(after).ok_or_else(malformed)?;
        if after.len() < size as usize {
            return Err(malformed());
        }
        let (payload, after) = after.split_at(size as usize);
        rest = after;
        if *id != CUSTOM {
            continue;
        }
        let (len, payload) = read_u32(payload).ok_or_else(malformed)?;
        if payload.len() < len as usize {
            return Err(malformed());
        }
        let (section_name, data) = payload.split_at(len as usize);
        if section_name == name.as_bytes() {
            return Ok(Some(data));
        }
    }
    Ok(None)
}

/// Decodes an unsigned LEB128 `u32`, returning it and the remaining bytes.
fn read_u32(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let mut value = 0u32;
    for (index, byte) in bytes.iter().enumerate().take(5) {
        value |= u32::from(byte & 0x7f).checked_shl(7 * index as u32)?;
        if byte & 0x80 == 0 {
            return Some((value, &bytes[index + 1..]));
        }
    }
    None
}

fn write_u32(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            return out.push(byte);
        }
        out.push(byte | 0x80);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_a_module() {
        let description = "x".repeat(300); // forces a two-byte section length
        let text = format!("id = demo\nversion = 1.2.3\napi = 2\ndescription = {description}\n");
        let manifest = read(&module_with_manifest(&text)).unwrap();
        assert_eq!((manifest.id.as_str(), manifest.version.as_str(), manifest.api), ("demo", "1.2.3", 2));
        assert_eq!(manifest.description, description);
    }

    #[test]
    fn finds_the_section_among_others() {
        // type section (id 1) with one empty function type, then an
        // unrelated custom section, then ours.
        let mut module = HEADER.to_vec();
        module.extend([1, 4, 1, 0x60, 0, 0]);
        module.extend([CUSTOM, 5, 4, b'n', b'a', b'm', b'e']);
        module.extend(&module_with_manifest("id = late\nversion = 1\napi = 2")[8..]);
        assert_eq!(read(&module).unwrap().id, "late");
    }

    #[test]
    fn explains_what_is_wrong() {
        assert!(read(&[1, 2, 3]).unwrap_err().contains("not a WebAssembly module"));
        assert!(read(&HEADER).unwrap_err().contains("no `rve.manifest` section"));
        assert!(read(&module_with_manifest("version = 1")).unwrap_err().contains("`id` is missing"));
        let mut truncated = module_with_manifest("id = a\nversion = 1\napi = 2");
        truncated.truncate(truncated.len() - 3);
        assert!(read(&truncated).unwrap_err().contains("not a WebAssembly module"));
    }
}
