//! Minimal audio.cpp metadata without any tensor data.
pub fn tagged(family: &str) -> Vec<u8> {
    let mut bytes = b"GGUF".to_vec();
    bytes.resize(24, 0);
    let key = b"audiocpp.model_spec.family";
    bytes.extend((key.len() as u64).to_le_bytes());
    bytes.extend(key);
    bytes.extend(8u32.to_le_bytes());
    bytes.extend((family.len() as u64).to_le_bytes());
    bytes.extend(family.as_bytes());
    bytes
}
