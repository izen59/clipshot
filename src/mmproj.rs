//! GGUF metadata helpers.
//!
//! EmbeddingGemma-2's mmproj advertises both a vision and an audio encoder. The
//! audio encoder is ~328 MB of the 555 MB projector and clipshot never sends
//! audio, but llama.cpp loads every advertised modality. Flipping the
//! `clip.has_audio_encoder` boolean to false makes it load vision only; the
//! audio tensors stay on disk but are never read into RAM or VRAM.
//!
//! There is no separate video encoder: video is sampled into images and handled
//! by the vision encoder.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{bail, Context, Result};

const GGUF_MAGIC: &[u8; 4] = b"GGUF";
const TYPE_BOOL: u32 = 7;
const TYPE_STRING: u32 = 8;
const TYPE_ARRAY: u32 = 9;
const MAX_KEY_LEN: u64 = 1024 * 1024;
const MAX_ARRAY_ELEMENTS: u64 = 1_000_000;
const MAX_METADATA_ENTRIES: u64 = 1_000_000;

/// Set `clip.has_audio_encoder=false` in place. Returns true when this call
/// changed the file, false when it was already vision-only or the key is absent.
pub fn disable_audio(path: &Path) -> Result<bool> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut reader = BufReader::new(file);

    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;
    if &magic != GGUF_MAGIC {
        bail!("{} is not a GGUF file", path.display());
    }

    let version = read_u32(&mut reader)?;
    if !(2..=3).contains(&version) {
        bail!("unsupported GGUF version {version}");
    }
    let _tensor_count = read_u64(&mut reader)?;
    let kv_count = read_u64(&mut reader)?;
    if kv_count > MAX_METADATA_ENTRIES {
        bail!("GGUF metadata has too many entries ({kv_count})");
    }

    for _ in 0..kv_count {
        let key = read_string(&mut reader)?;
        let value_type = read_u32(&mut reader)?;
        if key == "clip.has_audio_encoder" {
            if value_type != TYPE_BOOL {
                bail!("clip.has_audio_encoder has unexpected type {value_type}");
            }
            let offset = reader.stream_position()?;
            let mut value = [0u8; 1];
            reader.read_exact(&mut value)?;
            if value[0] == 0 {
                return Ok(false);
            }

            let mut writer = OpenOptions::new()
                .write(true)
                .open(path)
                .with_context(|| format!("opening {} for writing", path.display()))?;
            writer.seek(SeekFrom::Start(offset))?;
            writer.write_all(&[0])?;
            writer.sync_all()?;
            return Ok(true);
        }
        skip_value(&mut reader, value_type)?;
    }

    Ok(false)
}

fn read_u32(reader: &mut impl Read) -> Result<u32> {
    let mut bytes = [0u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(reader: &mut impl Read) -> Result<u64> {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_string(reader: &mut impl Read) -> Result<String> {
    let length = read_u64(reader)?;
    if length > MAX_KEY_LEN {
        bail!("GGUF string too long ({length} bytes)");
    }
    let mut bytes = vec![0u8; length as usize];
    reader.read_exact(&mut bytes)?;
    String::from_utf8(bytes).context("GGUF string is not UTF-8")
}

fn scalar_size(value_type: u32) -> Result<u64> {
    Ok(match value_type {
        0..=1 | 7 => 1,    // u8, i8, bool
        2..=3 => 2,        // u16, i16
        4..=6 => 4,        // u32, i32, f32
        10..=12 => 8,      // u64, i64, f64
        8 => return Ok(0), // handled as a length-prefixed string
        other => bail!("unknown GGUF value type {other}"),
    })
}

fn skip_value(reader: &mut (impl Read + Seek), value_type: u32) -> Result<()> {
    if value_type == TYPE_STRING {
        let length = read_u64(reader)?;
        seek_forward(reader, length)?;
        return Ok(());
    }

    if value_type == TYPE_ARRAY {
        let element_type = read_u32(reader)?;
        let count = read_u64(reader)?;
        if count > MAX_ARRAY_ELEMENTS {
            bail!("GGUF array too large ({count} elements)");
        }
        if element_type == TYPE_ARRAY {
            bail!("nested GGUF arrays are not supported");
        }
        if element_type == TYPE_STRING {
            for _ in 0..count {
                let length = read_u64(reader)?;
                seek_forward(reader, length)?;
            }
            return Ok(());
        }
        let size = scalar_size(element_type)?;
        seek_forward(reader, size.saturating_mul(count))?;
        return Ok(());
    }

    seek_forward(reader, scalar_size(value_type)?)
}

fn seek_forward(reader: &mut impl Seek, bytes: u64) -> Result<()> {
    let offset = i64::try_from(bytes).context("GGUF value is too large to seek")?;
    reader.seek(SeekFrom::Current(offset))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_string(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    fn push_string_kv(out: &mut Vec<u8>, key: &str, value: &str) {
        push_string(out, key);
        out.extend_from_slice(&TYPE_STRING.to_le_bytes());
        push_string(out, value);
    }

    fn push_bool_kv(out: &mut Vec<u8>, key: &str, value: bool) {
        push_string(out, key);
        out.extend_from_slice(&TYPE_BOOL.to_le_bytes());
        out.push(value as u8);
    }

    fn push_f32_array_kv(out: &mut Vec<u8>, key: &str, values: &[f32]) {
        push_string(out, key);
        out.extend_from_slice(&TYPE_ARRAY.to_le_bytes());
        out.extend_from_slice(&6u32.to_le_bytes()); // FLOAT32
        out.extend_from_slice(&(values.len() as u64).to_le_bytes());
        for value in values {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }

    fn write_fixture(path: &Path, with_audio: bool) {
        let mut out = Vec::new();
        out.extend_from_slice(GGUF_MAGIC);
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes()); // tensor count
        out.extend_from_slice(&(if with_audio { 3u64 } else { 2u64 }).to_le_bytes());
        push_string_kv(&mut out, "general.architecture", "clip");
        push_f32_array_kv(&mut out, "clip.vision.image_mean", &[0.0, 0.0, 0.0]);
        if with_audio {
            push_bool_kv(&mut out, "clip.has_audio_encoder", true);
        }
        std::fs::write(path, out).unwrap();
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "clipshot-mmproj-{}-{name}.gguf",
            std::process::id()
        ))
    }

    #[test]
    fn disables_audio_once() {
        let path = temp_path("audio");
        write_fixture(&path, true);

        assert!(disable_audio(&path).unwrap());
        assert!(!disable_audio(&path).unwrap());
        assert_eq!(audio_flag(&path), Some(0));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn missing_audio_key_is_a_noop() {
        let path = temp_path("no-audio");
        write_fixture(&path, false);
        assert!(!disable_audio(&path).unwrap());
        let _ = std::fs::remove_file(path);
    }

    fn audio_flag(path: &Path) -> Option<u8> {
        let bytes = std::fs::read(path).ok()?;
        let needle = b"clip.has_audio_encoder";
        let start = bytes
            .windows(needle.len())
            .position(|window| window == needle)?;
        Some(bytes[start + needle.len() + 4])
    }
}
